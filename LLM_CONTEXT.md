# LLM Context

Rust CLI (`viber-scheduler`, macOS) that turns Viber missed calls into Google Calendar callback events. User-facing documentation is in `README.md`.

## Layout

| File | Responsibility |
| --- | --- |
| `src/main.rs` | Command dispatch, `--help`, Ctrl+C handling |
| `src/tracker.rs` | `Config`, `Tracker`: inputs, slot search, events, persistence, monitor loop, `view` |
| `src/google.rs` | OAuth2 installed-app flow (PKCE), token storage and refresh, REST client |
| `src/parsing.rs` | Notification parsing, caller sanitising, manual timestamp parsing |
| `src/timeutil.rs` | Europe/Budapest to UTC, ISO timestamps |
| `src/tools.rs` | `auth`, `demo`, `autostart` |
| `src/logger.rs` | Rotating log file |
| `tests/scheduler.rs` | Offline end-to-end tests (mock HTTP, fake `sqlite3`/`osascript`) |
| `tests/cli.rs` | Binary tests with an isolated `HOME` |

## Data flow

1. Viber notifications from the last hour (`sqlite3` on the NotificationCenter database); if none, `manual_missed_calls.txt` (last 48 hours).
2. For each unprocessed call: bump the caller's count, list events 18:00-22:00, insert a 15-minute event in the first free slot.
3. Notify through `osascript`, then save `~/.viber_scheduler/data/viber_missed_calls.json`.

## Conventions

- Times are naive local wall-clock values; UTC conversion happens only for the events query.
- `Config` injects the home and work directories, API base URLs, external programs, browser opener and clock. Tests must stay offline.
- Caller names are untrusted input: keep AppleScript escaping in `Config::notify`.
- Several behaviours are kept from the Python original on purpose; see "Known limitations" in `README.md` before "fixing" them in passing.
