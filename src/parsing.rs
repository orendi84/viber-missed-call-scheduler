//! Viber notification parsing and manual-entry validation.

use std::sync::LazyLock;

use chrono::{NaiveDate, NaiveDateTime};
use regex::Regex;

/// Placeholder caller used when no supported notification format matches.
pub const UNKNOWN_CALLER: &str = "Unknown Caller";
/// Max characters of an unmatched notification payload written to the log.
pub const MAX_LOGGED_PAYLOAD_CHARS: usize = 120;

/// Python's `str.strip()` also strips the U+001C..U+001F separators.
pub fn strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

/// Supported formats (case-insensitive), tried in order.
static CALLER_PATTERNS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        r"(?i)from[\s\x1c-\x1f]+([^,\n]+)",
        r"(?i)([^:]+):[\s\x1c-\x1f]*missed",
        r"(?i)hívás[\s\x1c-\x1f]+([^,\n]+)",
    ]
    .map(|p| Regex::new(p).expect("static pattern"))
});

/// The caller name; `None` if no supported format matches, `Some("")` if one
/// matched with an empty name.
pub fn match_caller(data: &str) -> Option<String> {
    CALLER_PATTERNS
        .iter()
        .find_map(|p| p.captures(data))
        .map(|c| strip(&c[1]).to_string())
}

#[derive(Debug, PartialEq)]
pub struct Notification {
    pub time: String,
    pub caller: String,
    pub data: String,
    pub caller_unmatched: bool,
}

/// Parse `time|data` lines; lines that are not missed calls are dropped.
pub fn parse_notifications<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<Notification> {
    let mut calls = Vec::new();
    for line in lines {
        if strip(line).is_empty() {
            continue;
        }
        let mut parts = line.split('|');
        let (Some(time), Some(data)) = (parts.next(), parts.next()) else {
            continue;
        };
        let lower = data.to_lowercase();
        if !["missed call", "elmulasztott", "hívás"]
            .iter()
            .any(|k| lower.contains(k))
        {
            continue;
        }
        let matched = match_caller(data);
        if matched.as_deref() == Some("") {
            continue;
        }
        let caller_unmatched = matched.is_none();
        calls.push(Notification {
            time: time.to_string(),
            caller: matched.unwrap_or_else(|| UNKNOWN_CALLER.to_string()),
            data: data.to_string(),
            caller_unmatched,
        });
    }
    calls
}

/// Strip dangerous characters and cap at 100 characters.
pub fn validate_caller_name(name: &str) -> Result<String, &'static str> {
    if name.is_empty() {
        return Err("Invalid caller name");
    }
    let sanitized: String = strip(name)
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | '"' | '\'' | '\\') && !c.is_control())
        .take(100)
        .collect();
    if sanitized.is_empty() {
        return Err("Caller name cannot be empty after sanitization");
    }
    Ok(sanitized)
}

/// `strptime(s, '%Y-%m-%d %H:%M')`, with CPython's field widths.
pub fn parse_manual_time(s: &str) -> Option<NaiveDateTime> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^([0-9]{4})-(1[0-2]|0[1-9]|[1-9])-(3[01]|[12][0-9]|0[1-9]|[1-9]| [1-9])",
            r"\s+(2[0-3]|[01][0-9]|[0-9]):([0-5][0-9]|[0-9])$"
        ))
        .expect("static pattern")
    });
    let c = RE.captures(s)?;
    let n = |i: usize| c[i].trim().parse::<u32>().ok();
    let year = i32::try_from(n(1)?).ok().filter(|y| *y > 0)?;
    NaiveDate::from_ymd_opt(year, n(2)?, n(3)?)?.and_hms_opt(n(4)?, n(5)?, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_formats() {
        for (input, caller) in [
            ("Missed call from Anna", "Anna"),
            ("MISSED CALL FROM  Anna Kovács , mobile", "Anna Kovács"),
            ("Béla: missed call", "Béla"),
            ("Nem fogadott hívás Csaba", "Csaba"),
            ("NEM FOGADOTT HÍVÁS Csaba", "Csaba"),
        ] {
            let calls = parse_notifications([format!("t|{input}").as_str()]);
            assert_eq!(calls[0].caller, caller, "{input}");
            assert!(!calls[0].caller_unmatched);
        }
    }

    #[test]
    fn unmatched_is_flagged_and_empty_name_skipped() {
        let calls = parse_notifications(["t|Elmulasztott"]);
        assert_eq!(calls[0].caller, UNKNOWN_CALLER);
        assert!(calls[0].caller_unmatched);
        assert!(parse_notifications(["t|Missed call from   "]).is_empty());
    }

    #[test]
    fn irrelevant_lines_are_dropped() {
        assert!(parse_notifications(["", "  ", "no pipe missed call", "t|New message"]).is_empty());
        // Only the second field is inspected.
        assert!(parse_notifications(["t|hello|missed call from X"]).is_empty());
    }

    #[test]
    fn caller_validation() {
        assert_eq!(
            validate_caller_name(" <b>\"Jo'\\\u{1}\u{9f}e ").unwrap(),
            "bJoe"
        );
        let long = validate_caller_name(&"é".repeat(150)).unwrap();
        assert_eq!(long.chars().count(), 100);
        assert_eq!(validate_caller_name(""), Err("Invalid caller name"));
        assert!(validate_caller_name("<>").is_err());
    }

    #[test]
    fn manual_time_matches_strptime() {
        let ok = |s| parse_manual_time(s).map(|t| t.to_string());
        assert_eq!(ok("2025-09-11 14:30").unwrap(), "2025-09-11 14:30:00");
        assert_eq!(ok("2025-9-1  4:5").unwrap(), "2025-09-01 04:05:00");
        for bad in [
            "25-09-11 14:30",
            "2025-02-30 10:00",
            "2025-09-11 24:00",
            "2025-09-11 14:30:00",
            "2025-09-11T14:30",
            "tomorrow",
        ] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }
}
