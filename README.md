# 📞 Viber Missed Call Scheduler

**Never forget to call someone back again!**

A command-line tool that picks up Viber missed calls and creates 15-minute callback reminders in Google Calendar, from 6 PM onward, skipping slots that are already taken.

## ✨ Features

- 🕕 **6 PM scheduling**: first free 15-minute slot between 18:00 and 22:00 (22:00 if all are taken)
- 📅 **Google Calendar integration**: events in your primary calendar, Europe/Budapest (DST-safe)
- 🔢 **Call counting**: repeat callers are marked URGENT
- 📱 **macOS notifications** for each scheduled callback
- 💤 **Polling every 30 seconds**, with a watchdog that restarts the monitor

## 🚀 Quick Start

### Prerequisites

- macOS (notifications use `osascript`, the notification database is read with `sqlite3`)
- Rust 1.88+ ([rustup.rs](https://rustup.rs))
- Google account with the Calendar API (and Gmail API for the `auth` check)

### Build

```bash
cargo build --release
# binary: ./target/release/viber-scheduler  (or: cargo install --path .)
```

### Set up Google API access

1. In the [Google Cloud Console](https://console.cloud.google.com), create a project and enable the Calendar and Gmail APIs.
2. Create an OAuth 2.0 client of type "Desktop app" and save the JSON as `credentials.json` in the directory you run the tool from.
3. Run `./target/release/viber-scheduler auth` and grant access in the browser.

## Usage

```
viber-scheduler [COMMAND]

  (none), monitor  Run the monitor
  view             Show tracked missed calls from ./viber_missed_calls.json
  auth             Authenticate with Google and test Gmail + Calendar access
  autostart        Keep the monitor running (checks every 5 minutes)
  demo             Create two REAL test events and notifications
  -h, --help       Help
```

`autostart` runs the monitor **from your home directory**, so put `credentials.json` and `manual_missed_calls.txt` there when using it. To run it at login, add it to macOS Login Items or a LaunchAgent.

## Adding missed calls

Calls are read from Viber notifications of the last hour. If there are none (or macOS does not allow reading the notification database), they are read from `manual_missed_calls.txt` in the current directory:

```
2025-09-12 14:30 | John Smith
2025-09-12 16:45 | Maria Garcia
```

Only entries from the last 48 hours are processed, each one once. The file is created with instructions on first run.

Recognised notification texts: `... from <Name>`, `<Name>: missed ...`, `hívás <Name>`. Other missed-call texts are scheduled as "Unknown Caller" and logged.

## File locations

| Path | Content |
| --- | --- |
| `./credentials.json` | OAuth client secrets |
| `./manual_missed_calls.txt` | Manual input |
| `~/.viber_scheduler/auth/token.json` | OAuth token (mode 0600) |
| `~/.viber_scheduler/data/viber_missed_calls.json` | Processed calls and counts |
| `~/.viber_scheduler/logs/viber_scheduler.log` | Log, rotated at 10 MB, 5 backups |
| `~/viber_auto_start.log` | `autostart` log |

## Upgrading from the Python version

- Stop any running `viber_auto_start.py` and `viber_missed_calls_v2.py` processes first, to avoid duplicate events.
- The old `token.pickle` is not read. Run `viber-scheduler auth` once to sign in again.
- Processed-call data is kept: the file and its format are unchanged.

## Known limitations

- `view` and the startup backlog check read `viber_missed_calls.json` from the current directory, while the monitor saves it under `~/.viber_scheduler/data/`.
- If creating an event fails, the call is retried but the caller's missed-call count still increases on every attempt.
- Existing events are compared by wall-clock time, assuming your calendar returns Budapest times. Events with a negative UTC offset are ignored.

## 🔒 Security & Privacy

- Data goes only to Google (OAuth and Calendar/Gmail APIs); state is kept locally.
- `credentials.json`, tokens, logs and call data are excluded via `.gitignore`.

## Development

```bash
cargo test                                  # offline: mock HTTP, fake sqlite3/osascript
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## 📝 License

MIT, see [LICENSE](LICENSE).
