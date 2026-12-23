use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use viber_scheduler::tools;
use viber_scheduler::tracker::{Config, Tracker, view_missed_calls};

const HELP: &str = "\
Viber missed calls -> Google Calendar callback reminders (6 PM onward, Europe/Budapest)

Usage: viber-scheduler [COMMAND]

Commands:
  (none), monitor  Run the monitor: check for missed calls every 30 seconds
  view             Show tracked missed calls from ./viber_missed_calls.json
  auth             Authenticate with Google and test Gmail + Calendar access
  autostart        Keep the monitor running (checks every 5 minutes)
  demo             Create two real test events and macOS notifications

Options:
  -h, --help       Print this help

Any other first argument runs the monitor.

Files:
  ./credentials.json                  OAuth2 client secrets from Google Cloud Console
  ./manual_missed_calls.txt           Input, one 'YYYY-MM-DD HH:MM | Caller Name' per line
  ~/.viber_scheduler/auth/token.json  Stored OAuth2 token
  ~/.viber_scheduler/data/            Processed calls and per-caller counts
  ~/.viber_scheduler/logs/            Rotating logs";

fn main() -> ExitCode {
    let command = std::env::args_os()
        .nth(1)
        .map(|a| a.to_string_lossy().into_owned());
    let command = command.as_deref();
    if matches!(command, Some("-h" | "--help")) {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    match run(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Option<&str>) -> Result<(), String> {
    let home: PathBuf = std::env::home_dir().ok_or("cannot determine home directory")?;
    match command {
        Some("view") => view_missed_calls(std::path::Path::new(".")),
        Some("auth") => tools::test_connection(&Config::new(home)),
        Some("demo") => tools::demo(&Config::new(home)),
        Some("autostart") => {
            let stop = interrupt_flag()?;
            tools::autostart(&home, &mut |d| wait(&stop, d))
        }
        _ => {
            let mut tracker = Tracker::new(Config::new(home))?;
            // Installed after authentication so Ctrl+C still aborts the OAuth wait.
            let stop = interrupt_flag()?;
            tracker.run_monitor(&mut || wait(&stop, Duration::from_secs(30)))
        }
    }
}

fn interrupt_flag() -> Result<Arc<AtomicBool>, String> {
    let flag = Arc::new(AtomicBool::new(false));
    let handler_flag = flag.clone();
    ctrlc::set_handler(move || handler_flag.store(true, Ordering::SeqCst))
        .map_err(|e| e.to_string())?;
    Ok(flag)
}

/// Sleep for `duration`; returns false as soon as an interrupt is requested.
fn wait(stop: &AtomicBool, duration: Duration) -> bool {
    let start = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        if start.elapsed() >= duration {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}
