//! The built binary, run with an isolated HOME and working directory.

use std::path::Path;
use std::process::{Command, Output};

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_viber-scheduler"))
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn help() {
    let dir = tempfile::tempdir().unwrap();
    for flag in ["--help", "-h"] {
        let output = run(dir.path(), &[flag]);
        assert!(output.status.success());
        assert!(stdout(&output).contains("Usage: viber-scheduler [COMMAND]"));
    }
}

#[test]
fn view_without_data() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["view"]);
    assert!(output.status.success());
    assert_eq!(stdout(&output), "No missed calls data found yet.\n");
}

#[test]
fn view_prints_counts_in_file_order() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("viber_missed_calls.json"),
        r#"{"processed_calls": ["a", "b", "c"],
            "missed_call_counts": {"Zoé": 2, "Anna": 1},
            "last_updated": "2026-01-01T10:00:00"}"#,
    )
    .unwrap();
    let output = run(dir.path(), &["view"]);
    assert_eq!(
        stdout(&output),
        format!(
            "📞 VIBER MISSED CALLS TRACKER\n{}\n\n📊 Missed call counts by contact:\n   \
             Zoé: 2 missed calls\n   Anna: 1 missed calls\n\n\
             📈 Total processed calls: 3\nLast updated: 2026-01-01T10:00:00\n",
            "=".repeat(40)
        )
    );
}

#[test]
fn view_fails_on_corrupt_data() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("viber_missed_calls.json"), "{").unwrap();
    assert!(!run(dir.path(), &["view"]).status.success());
}
