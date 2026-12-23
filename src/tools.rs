//! The `auth`, `demo` and `autostart` commands.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use chrono::{Duration as Span, Local, NaiveDateTime};

use crate::google::Client;
use crate::tracker::{Config, event_text, followup_event};

/// Authenticate and report whether Gmail and Calendar are reachable.
pub fn test_connection(config: &Config) -> Result<(), String> {
    println!("🧪 Testing Google API connections...");

    match config.client() {
        Ok(Some(client)) => match client.gmail_profile() {
            Ok(profile) => {
                println!(
                    "✅ Gmail: Connected as {}",
                    profile["emailAddress"].as_str().unwrap_or("?")
                );
                println!(
                    "   Total messages: {}",
                    profile["messagesTotal"].as_u64().unwrap_or(0)
                );
            }
            Err(e) => println!("❌ Gmail error: {e}"),
        },
        Ok(None) => println!("❌ Gmail: Connection failed"),
        Err(e) => println!("❌ Gmail error: {e}"),
    }

    match config.client() {
        Ok(Some(client)) => match client.calendar_list() {
            Ok(list) => {
                let calendars = list["items"].as_array().cloned().unwrap_or_default();
                println!("✅ Calendar: Connected");
                println!("   Available calendars: {}", calendars.len());
                for cal in calendars.iter().take(3) {
                    println!("   - {}", cal["summary"].as_str().unwrap_or("?"));
                }
                if calendars.len() > 3 {
                    println!("   ... and {} more", calendars.len() - 3);
                }
            }
            Err(e) => println!("❌ Calendar error: {e}"),
        },
        Ok(None) => println!("❌ Calendar: Connection failed"),
        Err(e) => println!("❌ Calendar error: {e}"),
    }
    Ok(())
}

fn insert(
    client: Option<&Client>,
    title: &str,
    description: &str,
    start: NaiveDateTime,
) -> Result<String, String> {
    let created = client
        .ok_or("Google Calendar is not authenticated")?
        .insert_event(&followup_event(title, description, start))?;
    let id = created["id"].as_str().ok_or("response has no event id")?;
    Ok(id.chars().take(15).collect())
}

/// Create two real sample events (one single, one escalated) with notifications.
pub fn demo(config: &Config) -> Result<(), String> {
    println!("🧪 Testing Viber Missed Call → Calendar Workflow");
    println!("{}", "=".repeat(50));
    let client = config.client()?;

    let caller = "Teszt János";
    let call_time = (config.now)() - Span::minutes(5);
    let followup = call_time + Span::minutes(15);
    println!("📞 Simulating missed call from: {caller}");
    println!("Call time: {}", call_time.format("%H:%M:%S"));
    println!(
        "📅 Creating calendar reminder for: {}",
        followup.format("%H:%M:%S")
    );
    let (title, description) = event_text(caller, call_time, 1);
    match insert(client.as_ref(), &title, &description, followup) {
        Ok(id) => {
            println!("✅ Calendar event created successfully!");
            println!("   Title: {title}");
            println!(
                "   Time: {} ({})",
                followup.format("%H:%M"),
                followup.format("%Y-%m-%d")
            );
            println!("   Event ID: {id}...");
            let message = format!(
                "Missed: {}\n✅ Callback scheduled: {}",
                call_time.format("%H:%M"),
                followup.format("%H:%M")
            );
            match config.notify("Viber: Missed call", caller, &message) {
                Ok(()) => println!("📱 Notification sent: {caller}"),
                Err(e) => println!("⚠️ Notification error: {e}"),
            }
            println!("\n🎯 Workflow completed successfully!");
            println!("📱 Check your Google Calendar for the reminder");
            println!("🔔 You should have received a macOS notification");
        }
        Err(e) => println!("❌ Error creating calendar event: {e}"),
    }

    println!("\n🔄 Testing multiple missed calls scenario...");
    let caller = "Anna Kovács";
    let call_time = (config.now)() - Span::minutes(2);
    let followup = call_time + Span::minutes(15);
    let (title, description) = event_text(caller, call_time, 3);
    let urgent = insert(client.as_ref(), &title, &description, followup).and_then(|id| {
        println!("✅ URGENT calendar event created!");
        println!("   Title: {title}");
        println!("   Event ID: {id}...");
        let message = format!(
            "Utolsó hívás: {}\n⚠️ 3 elmulasztott hívás!\n✅ Visszahívási emlékeztető: {}",
            call_time.format("%H:%M"),
            followup.format("%H:%M")
        );
        config.notify(
            "Viber: 3x Elmulasztott hívás!",
            &format!("{caller} - SÜRGŐS"),
            &message,
        )
    });
    match urgent {
        Ok(()) => println!("📱 URGENT notification sent!"),
        Err(e) => println!("❌ Error: {e}"),
    }

    println!("\n🎉 All tests completed!");
    println!("📅 Check your Google Calendar for 2 new events");
    println!("🔔 You should have received 2 macOS notifications");
    Ok(())
}

fn log(home: &Path, message: &str) -> Result<(), String> {
    let line = format!("[{}] {message}", Local::now().format("%Y-%m-%d %H:%M:%S"));
    println!("{line}");
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("viber_auto_start.log"))
        .and_then(|mut f| writeln!(f, "{line}"))
        .map_err(|e| format!("cannot write auto-start log: {e}"))
}

/// `pgrep -f` pattern matching a monitor process but not `autostart`/`view`.
fn monitor_pattern(exe_name: &str) -> String {
    format!("{}( monitor)?$", regex::escape(exe_name))
}

fn is_monitor_running(pattern: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", pattern])
        .output()
        .is_ok_and(|o| !o.stdout.trim_ascii().is_empty())
}

/// Restart the monitor (run from the home directory) whenever it is not running.
/// `wait` sleeps and returns false on interrupt.
pub fn autostart(home: &Path, wait: &mut dyn FnMut(Duration) -> bool) -> Result<(), String> {
    log(home, "Viber Auto-Starter launched")?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let name = exe
        .file_name()
        .ok_or("cannot determine executable name")?
        .to_string_lossy();
    let pattern = monitor_pattern(&name);
    let mut child: Option<Child> = None;

    // Let the system settle after wake/boot.
    let mut running = wait(Duration::from_secs(10));
    while running {
        // Reap an exited monitor so it is not mistaken for a live one.
        if let Some(c) = child.as_mut() {
            let _ = c.try_wait();
        }
        if is_monitor_running(&pattern) {
            log(home, "✅ Monitor is running")?;
        } else {
            log(home, "Monitor not running, starting it...")?;
            let spawned = Command::new(&exe)
                .arg("monitor")
                .current_dir(home)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            match spawned {
                Ok(c) => {
                    log(home, &format!("Started Viber monitor with PID {}", c.id()))?;
                    child = Some(c);
                }
                Err(e) => log(home, &format!("Error starting monitor: {e}"))?,
            }
            if !wait(Duration::from_secs(5)) {
                break;
            }
            if let Some(c) = child.as_mut() {
                let _ = c.try_wait();
            }
            if is_monitor_running(&pattern) {
                log(home, "✅ Monitor started successfully")?;
            } else {
                log(home, "❌ Failed to start monitor, will retry in 60 seconds")?;
            }
        }
        running = wait(Duration::from_secs(300));
    }
    log(home, "Auto-starter stopped by user")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_matches_only_monitor_processes() {
        let re = regex::Regex::new(&monitor_pattern("viber-scheduler")).unwrap();
        assert!(re.is_match("/usr/local/bin/viber-scheduler"));
        assert!(re.is_match("./viber-scheduler monitor"));
        assert!(!re.is_match("viber-scheduler autostart"));
        assert!(!re.is_match("viber-scheduler view"));
    }
}
