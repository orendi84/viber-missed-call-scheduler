//! Europe/Budapest conversion and Python-compatible timestamp formatting.

use chrono::{Duration, LocalResult, NaiveDateTime, Offset, TimeZone, Timelike};
use chrono_tz::Europe::Budapest;

/// Convert a naive Europe/Budapest wall-clock time to naive UTC (DST-safe).
///
/// Transition days follow Python's `fold=0`: an ambiguous time takes the earlier
/// instant, a nonexistent time takes the offset in force before the jump.
pub fn budapest_local_to_utc(local: NaiveDateTime) -> NaiveDateTime {
    match Budapest.from_local_datetime(&local) {
        LocalResult::Single(t) => t.naive_utc(),
        LocalResult::Ambiguous(a, b) => a.naive_utc().min(b.naive_utc()),
        LocalResult::None => {
            let before = Budapest
                .offset_from_utc_datetime(&(local - Duration::days(1)))
                .fix();
            local - Duration::seconds(i64::from(before.local_minus_utc()))
        }
    }
}

/// `datetime.isoformat()`: microseconds only when non-zero.
pub fn isoformat(t: NaiveDateTime) -> String {
    let micros = t.nanosecond() / 1000;
    let base = t.format("%Y-%m-%dT%H:%M:%S").to_string();
    if micros == 0 {
        base
    } else {
        format!("{base}.{micros:06}")
    }
}

/// Parse a naive ISO 8601 timestamp; anything carrying an offset is rejected.
pub fn parse_naive_iso(s: &str) -> Option<NaiveDateTime> {
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(s: &str) -> NaiveDateTime {
        parse_naive_iso(s).unwrap()
    }

    #[track_caller]
    fn check(local: &str, utc: &str) {
        assert_eq!(budapest_local_to_utc(dt(local)), dt(utc));
    }

    #[test]
    fn winter_and_summer() {
        check("2026-01-15 18:00:00", "2026-01-15 17:00:00");
        check("2026-07-15 18:00:00", "2026-07-15 16:00:00");
    }

    #[test]
    fn spring_forward() {
        check("2026-03-28 18:00:00", "2026-03-28 17:00:00");
        check("2026-03-29 01:30:00", "2026-03-29 00:30:00");
        check("2026-03-29 02:30:00", "2026-03-29 01:30:00"); // nonexistent
        check("2026-03-29 18:00:00", "2026-03-29 16:00:00");
    }

    #[test]
    fn fall_back() {
        check("2026-10-24 18:00:00", "2026-10-24 16:00:00");
        check("2026-10-25 01:30:00", "2026-10-24 23:30:00");
        check("2026-10-25 02:30:00", "2026-10-25 00:30:00"); // ambiguous
        check("2026-10-25 18:00:00", "2026-10-25 17:00:00");
    }

    #[test]
    fn isoformat_matches_python() {
        assert_eq!(isoformat(dt("2026-01-01 18:00:00")), "2026-01-01T18:00:00");
        assert_eq!(
            isoformat(dt("2026-01-01 18:00:00.5")),
            "2026-01-01T18:00:00.500000"
        );
    }
}
