# AGENTS.md: viber-missed-call-scheduler

Instructions for any coding agent (Claude Code, Codex, Cursor, Gemini, Perplexity) working in this repo.

## Purpose

macOS Rust CLI (`viber-scheduler`) that picks up Viber missed calls and creates 15-minute callback reminders in Google Calendar, in the first free slot between 18:00 and 22:00 (Europe/Budapest, DST-safe). Repeat callers are marked URGENT, and each scheduled callback triggers a macOS notification. The repo is public.

## Layout

See `LLM_CONTEXT.md` for the full map. Summary:

- `src/main.rs`: command dispatch. `src/tracker.rs`: config, slot search, events, monitor loop. `src/google.rs`: OAuth2 PKCE flow, token storage and refresh, REST client. `src/parsing.rs`: notification and caller parsing. `src/timeutil.rs`: Budapest/UTC conversion. `src/tools.rs`: `auth`, `demo`, `autostart`. `src/logger.rs`.
- `tests/scheduler.rs`: offline end-to-end tests with mock HTTP and fake `sqlite3`/`osascript`. `tests/cli.rs`: binary tests with an isolated `HOME`.

## Commands and gates

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release
```

All must pass before merge, together with a clean `codex review --base origin/main`.

## Guardrails

- Tests must stay offline and must not touch the real calendar, notification database or home directory.
- `credentials.json` and OAuth tokens are secrets: never commit or log them.
- Caller names are untrusted input: keep the AppleScript escaping in `Config::notify`.
- Several behaviours are kept from the Python original on purpose; read "Known limitations" in `README.md` before changing them.

## Standing rules

- Rust is the default language for new tools, CLIs and backends whenever it makes sense. Write efficient, well-tested code.
- Security and performance are very important in every plan, change and review.
- Coding loop: Gemini 4 Neon plans, Claude Code builds, Codex reviews read-only with `codex review --base origin/main`. Squash-merge through a pull request only after the Codex review is clean and the local gates pass. GitHub Actions is currently blocked by billing, so local gates plus the Codex review are the merge gate.
- Dependabot pull requests are merged only with Gary's explicit yes.
- Never force-push, and never push directly to `main`. Work on a branch and open a pull request.
- No secrets (keys, tokens, passwords, credentials) in code, commits, command lines or logs.
- Never use the em dash character (U+2014) in anything written. Use commas, colons or hyphens.

## Keeping this file current

Any pull request that changes commands, structure, dependencies, workflow or rules must update `AGENTS.md` in the same pull request.
