//! Offline end-to-end tests: mock OAuth2/Calendar HTTP, fake sqlite3/osascript.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{NaiveDate, NaiveDateTime};
use serde_json::{Value, json};
use tempfile::TempDir;
use viber_scheduler::google::{ApiBase, GoogleAuth};
use viber_scheduler::tools;
use viber_scheduler::tracker::{Config, Tracker};

#[derive(Clone, Debug)]
struct Request {
    method: String,
    target: String,
    authorization: String,
    body: String,
}

type Requests = Arc<Mutex<Vec<Request>>>;

/// Serve one response per connection from `handler`, recording every request.
fn serve(handler: impl Fn(&Request) -> (u16, Value) + Send + 'static) -> (String, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Requests::default();
    let log = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = read_request(&stream);
            let (status, body) = handler(&request);
            log.lock().unwrap().push(request);
            let body = body.to_string();
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (url, requests)
}

fn read_request(stream: &TcpStream) -> Request {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap().to_string();
    let target = parts.next().unwrap().to_string();
    let (mut length, mut authorization) = (0, String::new());
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let Some((name, value)) = header.trim_end().split_once(": ") else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.parse().unwrap(),
            "authorization" => authorization = value.to_string(),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    Request {
        method,
        target,
        authorization,
        body: String::from_utf8(body).unwrap(),
    }
}

/// Calendar with the given events; inserts always succeed.
fn calendar(events: Value) -> impl Fn(&Request) -> (u16, Value) + Send + 'static {
    move |r| match r.method.as_str() {
        "GET" => (200, json!({"items": events})),
        _ => (200, json!({"id": "event-id-123456789"})),
    }
}

fn now() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 1, 15)
        .unwrap()
        .and_hms_opt(16, 0, 0)
        .unwrap()
}

fn script(path: &Path, body: &str) -> PathBuf {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

struct Env {
    dir: TempDir,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        let log = dir.path().join("osascript.log");
        script(
            &dir.path().join("osascript"),
            &format!("printf '%s\\n' \"$2\" >> '{}'", log.display()),
        );
        Env { dir }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    fn config(&self, server: &str) -> Config {
        let mut config = Config::new(self.path("home"));
        config.work_dir = self.path("work");
        config.api = ApiBase {
            calendar: format!("{server}/calendar"),
            gmail: format!("{server}/gmail"),
        };
        config.sqlite_bin = self.path("sqlite3");
        config.osascript_bin = self.path("osascript");
        config.open_browser = |_| panic!("browser must not be opened");
        config.now = now;
        config
    }

    fn write_token(&self, server: &str, expiry: &str) {
        let auth = self.path("home/.viber_scheduler/auth");
        fs::create_dir_all(&auth).unwrap();
        let token = json!({
            "token": "access-1", "refresh_token": "refresh-1",
            "token_uri": format!("{server}/token"),
            "client_id": "cid", "client_secret": "secret", "expiry": expiry,
        });
        fs::write(auth.join("token.json"), token.to_string()).unwrap();
    }

    fn manual(&self, content: &str) {
        fs::write(self.path("work/manual_missed_calls.txt"), content).unwrap();
    }

    fn notifications(&self, output: &str) {
        let db = self.path("home/Library/Application Support/NotificationCenter/db2");
        fs::create_dir_all(&db).unwrap();
        fs::write(db.join("db"), "").unwrap();
        script(
            &self.path("sqlite3"),
            &format!("cat <<'EOF'\n{output}\nEOF"),
        );
    }

    fn data(&self) -> Value {
        let path = self.path("home/.viber_scheduler/data/viber_missed_calls.json");
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn osascript_log(&self) -> String {
        fs::read_to_string(self.path("osascript.log")).unwrap_or_default()
    }
}

const FUTURE: &str = "2999-01-01T00:00:00Z";

fn inserted(requests: &Requests) -> Vec<Value> {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "POST" && r.target.starts_with("/calendar/"))
        .map(|r| serde_json::from_str(&r.body).unwrap())
        .collect()
}

#[test]
fn manual_call_creates_event_in_first_free_slot_once() {
    let env = Env::new();
    let (url, requests) = serve(calendar(json!([
        {"summary": "Dinner",
         "start": {"dateTime": "2026-01-15T18:00:00+01:00"},
         "end": {"dateTime": "2026-01-15T18:20:00+01:00"}},
        {"summary": "All day", "start": {"date": "2026-01-15"}, "end": {"date": "2026-01-16"}},
        // Negative offsets are not understood and are ignored.
        {"start": {"dateTime": "2026-01-15T18:30:00-05:00"},
         "end": {"dateTime": "2026-01-15T19:30:00-05:00"}},
    ])));
    env.write_token(&url, FUTURE);
    env.manual("# comment\n\n2026-01-15 14:30 | János Kovács\nbad line\nnope | X\n2026-01-10 10:00 | Old\n2026-01-20 10:00 | Future\n");

    let mut tracker = Tracker::new(env.config(&url)).unwrap();
    assert_eq!(tracker.process_missed_calls(), Ok(1));

    let list = requests.lock().unwrap()[0].clone();
    assert_eq!(list.authorization, "Bearer access-1");
    assert_eq!(
        list.target,
        "/calendar/calendars/primary/events?timeMin=2026-01-15T17%3A00%3A00Z\
         &timeMax=2026-01-15T21%3A00%3A00Z&singleEvents=true&orderBy=startTime"
    );
    assert_eq!(
        inserted(&requests),
        [json!({
            "summary": "📞 Call back: János Kovács",
            "description": "Follow-up for missed call\n\nCaller: János Kovács\n\
                            Missed call time: 14:30\nNumber of missed calls: 1",
            "start": {"dateTime": "2026-01-15T18:30:00", "timeZone": "Europe/Budapest"},
            "end": {"dateTime": "2026-01-15T18:45:00", "timeZone": "Europe/Budapest"},
            "reminders": {"useDefault": false,
                          "overrides": [{"method": "popup", "minutes": 0}]},
        })]
    );
    assert_eq!(
        env.osascript_log(),
        "display notification \"Missed: 14:30\n✅ Callback scheduled: 18:30\" \
         with title \"Viber: Missed call\" subtitle \"János Kovács\"\n"
    );
    let data = env.data();
    assert_eq!(
        data["processed_calls"],
        json!(["2026-01-15 14:30_János Kovács"])
    );
    assert_eq!(data["missed_call_counts"], json!({"János Kovács": 1}));
    assert_eq!(data["last_updated"], "2026-01-15T16:00:00");
    let file = env.path("home/.viber_scheduler/data/viber_missed_calls.json");
    assert_eq!(
        fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // A restart reloads the state and does not duplicate the event.
    let mut tracker = Tracker::new(env.config(&url)).unwrap();
    assert_eq!(tracker.process_missed_calls(), Ok(0));
    assert_eq!(inserted(&requests).len(), 1);
}

#[test]
fn notifications_take_priority_escalate_and_are_escaped() {
    let env = Env::new();
    let (url, requests) = serve(calendar(json!([])));
    env.write_token(&url, FUTURE);
    env.manual("2026-01-15 14:30 | Manual Person\n");
    env.notifications(
        "2026-01-15 15:00:00|Missed call from Eve\" & (do shell script \"x\") & \"\n\
         2026-01-15 14:00:00|Missed call from Anna\n\
         2026-01-15 13:00:00|Missed call from Anna\n\
         2026-01-15 12:00:00|elmulasztott",
    );

    let mut tracker = Tracker::new(env.config(&url)).unwrap();
    assert_eq!(tracker.process_missed_calls(), Ok(4));

    let events = inserted(&requests);
    assert_eq!(events[2]["summary"], "📞 URGENT - Call back: Anna (2x)");
    assert_eq!(events[3]["summary"], "📞 Call back: Unknown Caller");
    assert!(
        env.osascript_log()
            .contains(r#"subtitle "Eve\" & (do shell script \"x\") & \"""#)
    );
    assert!(
        env.data()["missed_call_counts"]
            .get("Manual Person")
            .is_none()
    );
    let log = fs::read_to_string(env.path("home/.viber_scheduler/logs/viber_scheduler.log"));
    assert!(
        log.unwrap()
            .contains("using placeholder. payload=\"elmulasztott\"")
    );
}

#[test]
fn full_calendar_falls_back_to_ten_pm() {
    let env = Env::new();
    let (url, _) = serve(calendar(json!([
        {"start": {"dateTime": "2026-01-15T17:00:00+01:00"},
         "end": {"dateTime": "2026-01-15T23:00:00+01:00"}}
    ])));
    env.write_token(&url, FUTURE);
    let tracker = Tracker::new(env.config(&url)).unwrap();
    assert_eq!(
        tracker.next_callback_time().to_string(),
        "2026-01-15 22:00:00"
    );
}

#[test]
fn api_failure_leaves_the_call_unprocessed() {
    let env = Env::new();
    let (url, _) = serve(|_| (500, json!({"error": "boom"})));
    env.write_token(&url, FUTURE);
    env.manual("2026-01-15 14:30 | Anna\n");
    let mut tracker = Tracker::new(env.config(&url)).unwrap();
    assert_eq!(
        tracker.next_callback_time().to_string(),
        "2026-01-15 18:00:00"
    );
    assert_eq!(tracker.process_missed_calls(), Ok(0));
    assert_eq!(tracker.process_missed_calls(), Ok(0));
    assert!(tracker.processed_calls.is_empty());
    // Inherited behaviour: the per-caller count still grows on each attempt.
    assert_eq!(tracker.missed_call_counts["Anna"], 2);
    assert_eq!(env.osascript_log(), "");
}

fn refreshing(r: &Request) -> (u16, Value) {
    if r.target == "/token" {
        (200, json!({"access_token": "access-2", "expires_in": 3600}))
    } else if r.authorization == "Bearer access-2" {
        (200, json!({"items": []}))
    } else {
        (401, json!({"error": "expired"}))
    }
}

#[test]
fn expired_token_is_refreshed_and_saved() {
    let env = Env::new();
    let (url, requests) = serve(refreshing);
    env.write_token(&url, "2000-01-01T00:00:00Z");
    let tracker = Tracker::new(env.config(&url)).unwrap();
    tracker.next_callback_time();

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].body.contains("grant_type=refresh_token"));
    assert!(requests[0].body.contains("refresh_token=refresh-1"));
    assert_eq!(requests[1].authorization, "Bearer access-2");
    let token = env.path("home/.viber_scheduler/auth/token.json");
    assert_eq!(
        fs::metadata(&token).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let saved: Value = serde_json::from_str(&fs::read_to_string(token).unwrap()).unwrap();
    assert_eq!(saved["token"], "access-2");
    assert_eq!(saved["refresh_token"], "refresh-1");
}

#[test]
fn rejected_token_is_refreshed_and_retried() {
    let env = Env::new();
    let (url, requests) = serve(refreshing);
    env.write_token(&url, FUTURE);
    Tracker::new(env.config(&url)).unwrap().next_callback_time();
    let targets: Vec<bool> = requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.target == "/token")
        .collect();
    assert_eq!(targets, [false, true, false]);
}

#[test]
fn failed_refresh_aborts_initialisation() {
    let env = Env::new();
    let (url, _) = serve(|_| (400, json!({"error": "invalid_grant"})));
    env.write_token(&url, "2000-01-01T00:00:00Z");
    let error = Tracker::new(env.config(&url)).err().unwrap();
    assert!(error.contains("invalid_grant"), "{error}");
}

static CONSENT_URL: Mutex<String> = Mutex::new(String::new());

/// Plays the browser: follow the consent URL's redirect back to the CLI.
fn fake_browser(consent: &str) {
    *CONSENT_URL.lock().unwrap() = consent.to_string();
    let url = url::Url::parse(consent).unwrap();
    let param = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .unwrap()
            .1
            .into_owned()
    };
    let (redirect, state) = (param("redirect_uri"), param("state"));
    std::thread::spawn(move || {
        let address = redirect.trim_start_matches("http://").trim_end_matches('/');
        let mut stream = TcpStream::connect(address).unwrap();
        write!(stream, "GET /?state={state}&code=the-code HTTP/1.1\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.contains("authentication flow has completed"));
    });
}

#[test]
fn oauth_installed_app_flow_with_pkce() {
    use base64::Engine;
    use sha2::{Digest, Sha256};

    let env = Env::new();
    let (url, requests) = serve(|_| {
        (
            200,
            json!({"access_token": "a", "refresh_token": "r", "expires_in": 3600}),
        )
    });
    let credentials = env.path("work/credentials.json");
    let secrets = json!({"installed": {
        "client_id": "cid", "client_secret": "secret",
        "auth_uri": format!("{url}/auth"), "token_uri": format!("{url}/token"),
    }});
    fs::write(&credentials, secrets.to_string()).unwrap();

    let auth = GoogleAuth::new(&env.path("home"), credentials).unwrap();
    let token = auth.authenticate(&fake_browser).unwrap().unwrap();
    assert_eq!(token.access_token, "a");

    let consent = url::Url::parse(&CONSENT_URL.lock().unwrap()).unwrap();
    let query: std::collections::HashMap<_, _> = consent.query_pairs().into_owned().collect();
    assert_eq!(query["access_type"], "offline");
    assert_eq!(query["scope"].split(' ').count(), 5);
    let body = requests.lock().unwrap()[0].body.clone();
    let form: std::collections::HashMap<_, _> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "the-code");
    assert_eq!(form["redirect_uri"], query["redirect_uri"]);
    assert_eq!(
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(form["code_verifier"].as_bytes())),
        query["code_challenge"]
    );

    // The stored token is reused without another sign-in.
    let again = auth.authenticate(&|_| panic!("no second sign-in")).unwrap();
    assert_eq!(again.unwrap().access_token, "a");
}

#[test]
fn without_credentials_the_monitor_still_runs() {
    let env = Env::new();
    env.manual("2026-01-15 14:30 | Anna\n");
    let mut tracker = Tracker::new(env.config("http://127.0.0.1:1")).unwrap();
    assert_eq!(tracker.process_missed_calls(), Ok(0));
}

#[test]
fn missing_manual_file_gets_a_private_template() {
    let env = Env::new();
    let tracker = Tracker::new(env.config("http://127.0.0.1:1")).unwrap();
    assert!(tracker.check_manual_missed_calls().is_empty());
    let path = env.path("work/manual_missed_calls.txt");
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("YYYY-MM-DD HH:MM | Caller Name")
    );
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn monitor_checks_backlog_and_saves_on_interrupt() {
    let env = Env::new();
    let (url, requests) = serve(calendar(json!([])));
    env.write_token(&url, FUTURE);
    env.manual("2026-01-15 14:30 | Anna\n");
    fs::write(
        env.path("work/viber_missed_calls.json"),
        r#"{"last_updated": "2026-01-15T09:00:00.123456"}"#,
    )
    .unwrap();
    let mut tracker = Tracker::new(env.config(&url)).unwrap();
    let mut waits = 0;
    tracker
        .run_monitor(&mut || {
            waits += 1;
            waits < 3
        })
        .unwrap();
    assert_eq!(waits, 3);
    assert_eq!(inserted(&requests).len(), 1);
    assert_eq!(env.data()["missed_call_counts"]["Anna"], 1);
}

#[test]
fn demo_and_auth_commands_call_the_apis() {
    let env = Env::new();
    let (url, requests) = serve(calendar(json!([])));
    env.write_token(&url, FUTURE);
    tools::demo(&env.config(&url)).unwrap();
    let events = inserted(&requests);
    assert_eq!(events[0]["summary"], "📞 Call back: Teszt János");
    assert_eq!(events[0]["start"]["dateTime"], "2026-01-15T16:10:00");
    assert_eq!(
        events[1]["summary"],
        "📞 URGENT - Call back: Anna Kovács (3x)"
    );
    assert!(
        env.osascript_log()
            .contains("Viber: 3x Elmulasztott hívás!")
    );

    tools::test_connection(&env.config(&url)).unwrap();
    let targets: Vec<String> = requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.target.clone())
        .collect();
    assert!(targets.contains(&"/gmail/users/me/profile".to_string()));
    assert!(targets.contains(&"/calendar/users/me/calendarList".to_string()));
}
