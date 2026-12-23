//! Missed-call tracking, slot search, calendar follow-ups and the monitor loop.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{Duration as Span, Local, NaiveDateTime};
use serde_json::{Map, Value, json};

use crate::google::{ApiBase, Client, GoogleAuth};
use crate::logger::Logger;
use crate::parsing::{self, MAX_LOGGED_PAYLOAD_CHARS, Notification};
use crate::timeutil::{budapest_local_to_utc, isoformat, parse_naive_iso};

const DATA_FILE: &str = "viber_missed_calls.json";
const MANUAL_FILE: &str = "manual_missed_calls.txt";

/// Environment the scheduler runs in; tests override these.
pub struct Config {
    pub home: PathBuf,
    /// Where `credentials.json` and the manual file live (the current directory).
    pub work_dir: PathBuf,
    pub api: ApiBase,
    pub sqlite_bin: PathBuf,
    pub osascript_bin: PathBuf,
    pub open_browser: fn(&str),
    /// Local wall-clock time.
    pub now: fn() -> NaiveDateTime,
}

impl Config {
    pub fn new(home: PathBuf) -> Self {
        Config {
            home,
            work_dir: PathBuf::from("."),
            api: ApiBase::default(),
            sqlite_bin: "sqlite3".into(),
            osascript_bin: "osascript".into(),
            open_browser: |url| {
                let opener = if cfg!(target_os = "macos") {
                    "open"
                } else {
                    "xdg-open"
                };
                // The URL is also printed, so a failure here is not fatal.
                let _ = Command::new(opener).arg(url).status();
            },
            now: || Local::now().naive_local(),
        }
    }

    pub fn client(&self) -> Result<Option<Client>, String> {
        let auth = GoogleAuth::new(&self.home, self.work_dir.join("credentials.json"))?;
        let token = auth.authenticate(&self.open_browser)?;
        Ok(token.map(|t| Client::new(self.api.clone(), t)))
    }

    /// Show a macOS notification.
    pub fn notify(&self, title: &str, subtitle: &str, message: &str) -> Result<(), String> {
        // Caller names come from notification payloads: escape them so a crafted
        // name cannot break out of the AppleScript string literal.
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "display notification \"{}\" with title \"{}\" subtitle \"{}\"",
            esc(message),
            esc(title),
            esc(subtitle)
        );
        let status = Command::new(&self.osascript_bin)
            .arg("-e")
            .arg(script)
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("osascript failed: {status}"))
        }
    }
}

#[derive(Debug, Clone)]
pub enum CallTime {
    /// `YYYY-MM-DD HH:MM:SS` as reported by the notification database.
    Text(String),
    Manual(NaiveDateTime),
}

impl CallTime {
    fn datetime(&self) -> Result<NaiveDateTime, String> {
        match self {
            CallTime::Manual(t) => Ok(*t),
            CallTime::Text(s) => NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
                .map_err(|e| format!("invalid call time {s:?}: {e}")),
        }
    }

    fn display(&self) -> String {
        match self {
            CallTime::Manual(t) => t.format("%Y-%m-%d %H:%M:%S").to_string(),
            CallTime::Text(s) => s.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MissedCall {
    pub time: CallTime,
    pub caller: String,
    pub call_id: String,
}

/// The event body for a follow-up.
pub fn followup_event(title: &str, description: &str, start: NaiveDateTime) -> Value {
    json!({
        "summary": title,
        "description": description,
        "start": {"dateTime": isoformat(start), "timeZone": "Europe/Budapest"},
        "end": {"dateTime": isoformat(start + Span::minutes(15)), "timeZone": "Europe/Budapest"},
        "reminders": {"useDefault": false, "overrides": [{"method": "popup", "minutes": 0}]},
    })
}

/// Title and description of a follow-up event.
pub fn event_text(caller: &str, call_time: NaiveDateTime, count: u64) -> (String, String) {
    let at = call_time.format("%H:%M");
    if count == 1 {
        (
            format!("📞 Call back: {caller}"),
            format!(
                "Follow-up for missed call\n\nCaller: {caller}\nMissed call time: {at}\n\
                 Number of missed calls: {count}"
            ),
        )
    } else {
        (
            format!("📞 URGENT - Call back: {caller} ({count}x)"),
            format!(
                "MULTIPLE missed calls - follow-up required!\n\nCaller: {caller}\n\
                 Last missed call: {at}\nNumber of missed calls: {count}\n\
                 ⚠️ Multiple attempts - might be important!"
            ),
        )
    }
}

/// Run a command, returning (exit status ok, stdout).
fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<(bool, Vec<u8>), String> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Subprocess error: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("Subprocess error: no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).map(|_| out)
    });
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            let out = reader
                .join()
                .map_err(|_| "Subprocess error: reader failed")?
                .map_err(|e| format!("Subprocess error: {e}"))?;
            return Ok((status.success(), out));
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Command timed out after {}s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Universal-newline translation, as Python's text mode does.
fn universal_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn read_data(path: &Path) -> Result<Option<Value>, String> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("invalid JSON in {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

pub struct Tracker {
    config: Config,
    logger: Logger,
    calendar: Option<Client>,
    data_dir: PathBuf,
    pub processed_calls: BTreeSet<String>,
    pub missed_call_counts: Map<String, Value>,
}

impl Tracker {
    pub fn new(config: Config) -> Result<Self, String> {
        let state = config.home.join(".viber_scheduler");
        let mkdir = |dir: &Path| {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))
        };
        let log_dir = state.join("logs");
        mkdir(&log_dir)?;
        let logger = Logger::new("viber_scheduler", Some(log_dir.join("viber_scheduler.log")));
        logger.info("Initializing Viber Missed Call Tracker with security enhancements");

        let data_dir = state.join("data");
        let mut tracker = Tracker {
            config,
            logger,
            calendar: None,
            data_dir,
            processed_calls: BTreeSet::new(),
            missed_call_counts: Map::new(),
        };
        let init = tracker.config.client().and_then(|client| {
            tracker.calendar = client;
            mkdir(&tracker.data_dir)?;
            tracker.load_processed_data()
        });
        if let Err(e) = init {
            tracker
                .logger
                .error(&format!("Failed to initialize tracker: {e}"));
            return Err(e);
        }
        tracker
            .logger
            .info("Viber Missed Call Tracker initialized successfully");
        Ok(tracker)
    }

    fn load_processed_data(&mut self) -> Result<(), String> {
        let Some(data) = read_data(&self.data_dir.join(DATA_FILE))? else {
            self.logger
                .info("No existing data file found, starting fresh");
            return Ok(());
        };
        if let Some(calls) = data["processed_calls"].as_array() {
            self.processed_calls = calls
                .iter()
                .filter_map(|c| c.as_str().map(str::to_string))
                .collect();
        }
        if let Some(counts) = data["missed_call_counts"].as_object() {
            self.missed_call_counts = counts.clone();
        }
        self.logger.info(&format!(
            "Loaded {} processed calls",
            self.processed_calls.len()
        ));
        Ok(())
    }

    /// Atomically write the data file with owner-only permissions.
    pub fn save_processed_data(&self) -> Result<(), String> {
        let data_file = self.data_dir.join(DATA_FILE);
        let temp = data_file.with_extension("json.tmp");
        let data = json!({
            "processed_calls": self.processed_calls,
            "missed_call_counts": self.missed_call_counts,
            "last_updated": isoformat((self.config.now)()),
        });
        let write = || -> std::io::Result<()> {
            let mut file = fs::File::create(&temp)?;
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
            file.write_all(format!("{data:#}").as_bytes())?;
            fs::rename(&temp, &data_file)
        };
        write().map_err(|e| {
            let message = format!("Failed to save data: {e}");
            self.logger.error(&message);
            message
        })?;
        self.logger.info(&format!(
            "Saved {} processed calls to secure storage",
            self.processed_calls.len()
        ));
        Ok(())
    }

    /// Missed calls from the macOS notification database (last hour).
    pub fn check_viber_notifications(&self) -> Vec<Notification> {
        self.logger
            .info("Checking Viber notifications for missed calls");
        let db = self
            .config
            .home
            .join("Library/Application Support/NotificationCenter/db2/db");
        if !db.exists() {
            self.logger.warning("Notification database not found");
            return Vec::new();
        }
        let query = "SELECT datetime(delivered_date + 978307200, 'unixepoch', 'localtime') as time, \
                     data FROM record WHERE bundleid = 'com.viber.osx' \
                     AND delivered_date > (strftime('%s', datetime('now', '-1 hour')) - 978307200) \
                     ORDER BY delivered_date DESC;";
        let mut cmd = Command::new(&self.config.sqlite_bin);
        cmd.arg(&db).arg(query);
        let output = run_with_timeout(&mut cmd, Duration::from_secs(10)).and_then(|(ok, out)| {
            String::from_utf8(out)
                .map(|s| (ok, s))
                .map_err(|e| format!("Subprocess error: {e}"))
        });
        match output {
            Ok((true, stdout)) => {
                let stdout = universal_newlines(&stdout);
                self.parse_viber_notifications(parsing::strip(&stdout).split('\n'))
            }
            Ok((false, _)) => {
                self.logger.warning("Database query returned an error code");
                Vec::new()
            }
            Err(e) => {
                self.logger
                    .error(&format!("Failed to query notification database: {e}"));
                Vec::new()
            }
        }
    }

    /// Parse notification lines, logging any caller that could not be matched.
    pub fn parse_viber_notifications<'a>(
        &self,
        lines: impl IntoIterator<Item = &'a str>,
    ) -> Vec<Notification> {
        let calls = parsing::parse_notifications(lines);
        for call in calls.iter().filter(|c| c.caller_unmatched) {
            let payload: String = call.data.chars().take(MAX_LOGGED_PAYLOAD_CHARS).collect();
            self.logger.warning(&format!(
                "No supported caller format in missed-call notification; \
                 using placeholder. payload={payload:?}"
            ));
        }
        calls
    }

    /// New calls from `manual_missed_calls.txt`, creating a template if absent.
    pub fn check_manual_missed_calls(&self) -> Vec<MissedCall> {
        let path = self.config.work_dir.join(MANUAL_FILE);
        if !path.exists() {
            let template = "# Add missed calls manually for testing:\n\
                            # Format: YYYY-MM-DD HH:MM | Caller Name\n\
                            # Example: 2025-09-11 14:30 | János Kovács\n\n";
            let created = fs::write(&path, template)
                .and_then(|()| fs::set_permissions(&path, fs::Permissions::from_mode(0o600)));
            match created {
                Ok(()) => self
                    .logger
                    .info("Created manual missed calls template file"),
                Err(e) => self
                    .logger
                    .error(&format!("Failed to create template file: {e}")),
            }
            return Vec::new();
        }
        match fs::metadata(&path) {
            Ok(m) if m.len() > 1024 * 1024 => {
                self.logger.error("Manual missed calls file too large");
                return Vec::new();
            }
            Ok(_) => {}
            Err(e) => {
                self.logger.error(&format!("Error checking file size: {e}"));
                return Vec::new();
            }
        }

        let mut calls = Vec::new();
        match fs::read_to_string(&path) {
            Ok(text) => {
                for (index, line) in universal_newlines(&text).split('\n').enumerate() {
                    if let Some(call) = self.parse_manual_line(index + 1, parsing::strip(line)) {
                        calls.push(call);
                    }
                }
            }
            Err(e) => self
                .logger
                .error(&format!("Error reading manual missed calls: {e}")),
        }
        self.logger
            .info(&format!("Found {} new manual missed calls", calls.len()));
        calls
    }

    fn parse_manual_line(&self, line_num: usize, line: &str) -> Option<MissedCall> {
        if line.starts_with('#') {
            return None;
        }
        let (time_str, caller_raw) = line.split_once('|')?;
        let time_str = parsing::strip(time_str);
        let caller = match parsing::validate_caller_name(parsing::strip(caller_raw)) {
            Ok(caller) => caller,
            Err(e) => {
                self.logger
                    .error(&format!("Line {line_num}: Security error - {e}"));
                return None;
            }
        };
        let Some(call_time) = parsing::parse_manual_time(time_str) else {
            self.logger.warning(&format!(
                "Line {line_num}: Invalid format - time data {time_str:?} \
                 does not match format '%Y-%m-%d %H:%M'"
            ));
            return None;
        };
        let now = (self.config.now)();
        if call_time > now + Span::days(1) {
            self.logger
                .warning(&format!("Line {line_num}: Future date ignored: {time_str}"));
            return None;
        }
        // 48 hours, to cover weekend sleeps.
        if now - call_time >= Span::hours(48) {
            return None;
        }
        let call_id = format!("{time_str}_{caller}");
        if self.processed_calls.contains(&call_id) {
            return None;
        }
        Some(MissedCall {
            time: CallTime::Manual(call_time),
            caller,
            call_id,
        })
    }

    /// The first free 15-minute slot from 18:00; 22:00 if all are taken, 18:00
    /// if the calendar cannot be queried.
    pub fn next_callback_time(&self) -> NaiveDateTime {
        let base = (self.config.now)()
            .date()
            .and_hms_opt(18, 0, 0)
            .expect("18:00 is a valid time");
        self.find_slot(base).unwrap_or_else(|e| {
            println!("Error finding callback time: {e}");
            base
        })
    }

    fn find_slot(&self, base: NaiveDateTime) -> Result<NaiveDateTime, String> {
        let calendar = self
            .calendar
            .as_ref()
            .ok_or("Google Calendar is not authenticated")?;
        let utc = |t| format!("{}Z", isoformat(budapest_local_to_utc(t)));
        let result = calendar.list_events(&utc(base), &utc(base + Span::hours(4)))?;
        let events = result["items"].as_array().cloned().unwrap_or_default();
        println!(
            "   🔍 Found {} existing events between 6-10 PM",
            events.len()
        );

        let mut slot = base;
        for _ in 0..16 {
            let slot_end = slot + Span::minutes(15);
            let mut free = true;
            for event in &events {
                let time_of = |key: &str| -> Result<Option<&str>, String> {
                    let field = event
                        .get(key)
                        .and_then(Value::as_object)
                        .ok_or_else(|| format!("event without '{key}'"))?;
                    Ok(field
                        .get("dateTime")
                        .or_else(|| field.get("date"))
                        .and_then(Value::as_str))
                };
                let (start, end) = (time_of("start")?, time_of("end")?);
                if start.is_some_and(|s| !s.contains('T')) {
                    continue; // all-day event
                }
                // Only a '+hh:mm' or 'Z' suffix is dropped; the rest is wall-clock time.
                let wall = |s: Option<&str>| {
                    s.and_then(|s| s.split('+').next())
                        .and_then(|s| s.split('Z').next())
                        .and_then(parse_naive_iso)
                };
                let (Some(event_start), Some(event_end)) = (wall(start), wall(end)) else {
                    println!("   ⚠️ Error parsing event time: {start:?} - {end:?}");
                    continue;
                };
                if slot < event_end && slot_end > event_start {
                    println!(
                        "   ❌ Slot {} conflicts with: {}",
                        slot.format("%H:%M"),
                        event["summary"].as_str().unwrap_or("Event")
                    );
                    free = false;
                    break;
                }
            }
            if free {
                println!("   ✅ Found free slot: {}", slot.format("%H:%M"));
                return Ok(slot);
            }
            slot = slot_end;
        }
        Ok(base + Span::hours(4))
    }

    /// Create the follow-up event; returns its start time on success.
    pub fn create_calendar_followup(
        &self,
        caller: &str,
        call_time: &CallTime,
        count: u64,
    ) -> Option<NaiveDateTime> {
        let create = || -> Result<NaiveDateTime, String> {
            let call_datetime = call_time.datetime()?;
            let start = self.next_callback_time();
            let (title, description) = event_text(caller, call_datetime, count);
            let calendar = self
                .calendar
                .as_ref()
                .ok_or("Google Calendar is not authenticated")?;
            let created = calendar.insert_event(&followup_event(&title, &description, start))?;
            if created["id"].as_str().is_none() {
                return Err("response has no event id".into());
            }
            println!("✅ Calendar event created: {title}");
            println!(
                "   Time: {} ({})",
                start.format("%H:%M"),
                start.format("%Y-%m-%d")
            );
            Ok(start)
        };
        create()
            .inspect_err(|e| println!("❌ Error creating calendar event: {e}"))
            .ok()
    }

    fn send_notification(
        &self,
        caller: &str,
        call_time: &CallTime,
        count: u64,
        followup: NaiveDateTime,
    ) -> Result<(), String> {
        let at = call_time.datetime()?.format("%H:%M").to_string();
        let callback = followup.format("%H:%M");
        let (title, subtitle, message) = if count == 1 {
            (
                "Viber: Missed call".to_string(),
                caller.to_string(),
                format!("Missed: {at}\n✅ Callback scheduled: {callback}"),
            )
        } else {
            (
                format!("Viber: {count}x Missed calls!"),
                format!("{caller} - URGENT"),
                format!(
                    "Last call: {at}\n⚠️ {count} missed calls!\n✅ Callback scheduled: {callback}"
                ),
            )
        };
        if let Err(e) = self.config.notify(&title, &subtitle, &message) {
            println!("Notification error: {e}");
        }
        Ok(())
    }

    /// Process new missed calls; returns how many got a follow-up.
    pub fn process_missed_calls(&mut self) -> Result<usize, String> {
        let mut calls: Vec<MissedCall> = self
            .check_viber_notifications()
            .into_iter()
            .map(|n| MissedCall {
                call_id: format!("{}_{}", n.time, n.caller),
                time: CallTime::Text(n.time),
                caller: n.caller,
            })
            .collect();
        // Fall back to the manual file (there is no other automatic detection).
        if calls.is_empty() {
            calls = self.check_manual_missed_calls();
        }

        let mut processed = 0;
        for call in calls {
            if self.processed_calls.contains(&call.call_id) {
                continue;
            }
            let count = self
                .missed_call_counts
                .get(&call.caller)
                .and_then(Value::as_u64)
                .unwrap_or(0)
                + 1;
            self.missed_call_counts
                .insert(call.caller.clone(), count.into());

            println!("\n📞 New missed call: {}", call.caller);
            println!("   Time: {}", call.time.display());
            println!("   Missed calls from this person: {count}");

            if let Some(followup) = self.create_calendar_followup(&call.caller, &call.time, count) {
                self.send_notification(&call.caller, &call.time, count, followup)?;
                self.processed_calls.insert(call.call_id);
                processed += 1;
            }
        }

        if processed > 0 {
            println!("\n✅ Processed {processed} new missed calls");
            self.save_processed_data()?;
        }
        Ok(processed)
    }

    /// Process the backlog if the last run was more than two hours ago.
    pub fn check_wake_up_backlog(&mut self) -> Result<(), String> {
        println!("🌅 Checking for missed calls while system was offline...");
        // Reads the current directory, not the data directory (unchanged behaviour).
        let Some(data) = read_data(&self.config.work_dir.join(DATA_FILE))? else {
            println!("📝 First time running, no backlog to check");
            return Ok(());
        };
        let Some(last) = data["last_updated"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let last = parse_naive_iso(last).ok_or_else(|| format!("invalid last_updated: {last}"))?;
        let since = (self.config.now)() - last;
        if since > Span::hours(2) {
            println!("⏰ System was offline for {} hours", since.num_hours());
            println!("🔍 Checking for backlog missed calls...");
            match self.process_missed_calls()? {
                0 => println!("📭 No missed calls found during offline period"),
                n => println!("✅ Processed {n} missed calls from offline period"),
            }
        } else {
            println!("✅ System was recently active, no backlog check needed");
        }
        Ok(())
    }

    /// Poll until `wait` returns false (interrupt).
    pub fn run_monitor(&mut self, wait: &mut dyn FnMut() -> bool) -> Result<(), String> {
        println!("📞 Viber Missed Call Tracker Started");
        println!("📅 Creating 15-minute follow-up calendar tasks");
        println!("🔢 Tracking missed call counts per contact");
        println!("📝 Manual testing: Edit 'manual_missed_calls.txt' to add test calls");
        println!("💤 Handles MacBook sleep/wake scenarios automatically");
        println!("\nPress Ctrl+C to stop\n");

        self.check_wake_up_backlog()?;

        loop {
            match self.process_missed_calls() {
                Ok(0) => {
                    print!(".");
                    let _ = std::io::stdout().flush();
                }
                Ok(_) => {}
                Err(e) => {
                    println!("\n❌ Error in monitor: {e}");
                    return self.save_processed_data();
                }
            }
            if !wait() {
                println!("\n\n🛑 Stopping Viber missed call tracker...");
                return self.save_processed_data();
            }
        }
    }
}

/// Print the statistics in `<dir>/viber_missed_calls.json`.
pub fn view_missed_calls(dir: &Path) -> Result<(), String> {
    let Some(data) = read_data(&dir.join(DATA_FILE))? else {
        println!("No missed calls data found yet.");
        return Ok(());
    };
    println!("📞 VIBER MISSED CALLS TRACKER");
    println!("{}", "=".repeat(40));
    if let Some(counts) = data["missed_call_counts"].as_object()
        && !counts.is_empty()
    {
        println!("\n📊 Missed call counts by contact:");
        for (caller, count) in counts {
            println!("   {caller}: {count} missed calls");
        }
    }
    let total = data["processed_calls"].as_array().map_or(0, Vec::len);
    println!("\n📈 Total processed calls: {total}");
    if let Some(last) = data["last_updated"].as_str().filter(|s| !s.is_empty()) {
        println!("Last updated: {last}");
    }
    Ok(())
}
