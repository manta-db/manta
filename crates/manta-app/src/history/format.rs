//! How runs read in the History drawer: day headers, times, durations, outcomes and previews.

use std::fmt::Display;

use chrono::{DateTime, Days, TimeZone};

use super::{Outcome, Run, Scope, Source, TimeRange};

/// Characters of SQL a list row keeps (the detail shows it whole).
pub const PREVIEW_CHARS: usize = 400;

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;

fn local<Tz: TimeZone>(ms: u64, tz: &Tz) -> DateTime<Tz> {
    tz.timestamp_millis_opt(ms as i64)
        .single()
        .unwrap_or_else(|| tz.timestamp_millis_opt(0).unwrap())
}

/// `TODAY`, `YESTERDAY`, or the local date (`Thu 26 Nov 2026`) of a run.
pub fn day_label<Tz: TimeZone>(at_ms: u64, now_ms: u64, tz: &Tz) -> String
where
    Tz::Offset: Display,
{
    let day = local(at_ms, tz);
    let today = local(now_ms, tz).date_naive();
    if day.date_naive() == today {
        "TODAY".into()
    } else if Some(day.date_naive()) == today.checked_sub_days(Days::new(1)) {
        "YESTERDAY".into()
    } else {
        day.format("%a %-d %b %Y").to_string()
    }
}

/// Local time of day: `14:32`.
pub fn clock<Tz: TimeZone>(at_ms: u64, tz: &Tz) -> String
where
    Tz::Offset: Display,
{
    local(at_ms, tz).format("%H:%M").to_string()
}

/// Local date and time: `Sat 28 Nov 2026, 09:05:00`.
pub fn full_time<Tz: TimeZone>(at_ms: u64, tz: &Tz) -> String
where
    Tz::Offset: Display,
{
    local(at_ms, tz)
        .format("%a %-d %b %Y, %H:%M:%S")
        .to_string()
}

/// Whole milliseconds: `16 ms`, or `<1 ms`.
pub fn fmt_duration(ms: u64) -> String {
    if ms == 0 {
        "<1 ms".into()
    } else {
        format!("{ms} ms")
    }
}

/// `12 rows`, `1 row`, `4 affected`, `plan`, or the error's first line.
pub fn outcome_text(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Rows(1) => "1 row".into(),
        Outcome::Rows(n) => format!("{n} rows"),
        Outcome::Affected(n) => format!("{n} affected"),
        Outcome::Plan => "plan".into(),
        Outcome::Error(message) => message
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or_default()
            .to_string(),
    }
}

/// The tag of an Explain run.
pub fn source_tag(source: Source) -> Option<&'static str> {
    match source {
        Source::Query => None,
        Source::Explain => Some("Explain"),
        Source::ExplainAnalyze => Some("Explain Analyze"),
    }
}

/// Where a run ran, when the scope spans more than one database: the database within a
/// connection, `connection · database` across all of them.
pub fn place(run: &Run, connection_name: &str, scope: &Scope) -> Option<String> {
    match scope {
        Scope::Database(_) => None,
        Scope::Connection(_) => Some(run.database.clone()),
        Scope::All => Some(format!("{connection_name} · {}", run.database)),
    }
}

/// The SQL on one line (whitespace collapsed), cut to [`PREVIEW_CHARS`].
pub fn preview(sql: &str) -> String {
    let mut out = String::new();
    for (n, word) in sql.split_whitespace().enumerate() {
        if n > 0 {
            out.push(' ');
        }
        out.push_str(word);
        if out.len() > PREVIEW_CHARS * 4 {
            break;
        }
    }
    if out.chars().count() > PREVIEW_CHARS {
        out = out.chars().take(PREVIEW_CHARS).collect();
        out.push('…');
    }
    out
}

/// The earliest time a range keeps; `None` for all time.
pub fn since_ms<Tz: TimeZone>(range: TimeRange, now_ms: u64, tz: &Tz) -> Option<u64> {
    match range {
        TimeRange::All => None,
        TimeRange::LastHour => Some(now_ms.saturating_sub(HOUR_MS)),
        TimeRange::Today => {
            let midnight = local(now_ms, tz)
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .and_then(|naive| tz.from_local_datetime(&naive).earliest());
            Some(match midnight {
                Some(m) => m.timestamp_millis().max(0) as u64,
                None => now_ms.saturating_sub(now_ms % DAY_MS),
            })
        }
        TimeRange::Last7Days => Some(now_ms.saturating_sub(7 * DAY_MS)),
        TimeRange::Last4Weeks => Some(now_ms.saturating_sub(28 * DAY_MS)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::*;
    use chrono::FixedOffset;
    use manta_core::connection::WorktreeKey;

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(7 * 3600).unwrap()
    }

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> u64 {
        tz().with_ymd_and_hms(y, mo, d, h, mi, 0)
            .unwrap()
            .timestamp_millis() as u64
    }

    fn run_of(outcome: Outcome) -> Run {
        Run {
            id: 1,
            connection_id: "c1".into(),
            connection_name: "old name".into(),
            database: "shop".into(),
            source: Source::Query,
            sql: "select 1".into(),
            at_ms: 0,
            duration_ms: 0,
            outcome,
        }
    }

    #[test]
    fn day_labels_follow_local_midnight() {
        let now = at(2026, 11, 28, 10, 0);
        assert_eq!(day_label(at(2026, 11, 28, 0, 0), now, &tz()), "TODAY");
        assert_eq!(day_label(at(2026, 11, 27, 23, 59), now, &tz()), "YESTERDAY");
        assert_eq!(day_label(at(2026, 11, 27, 0, 0), now, &tz()), "YESTERDAY");
        assert_eq!(
            day_label(at(2026, 11, 26, 23, 59), now, &tz()),
            "Thu 26 Nov 2026"
        );
        assert_eq!(
            day_label(at(2025, 12, 31, 12, 0), now, &tz()),
            "Wed 31 Dec 2025"
        );
        // A run stamped later than now (clock skew) gets its own date, never a panic.
        assert_eq!(
            day_label(at(2026, 11, 30, 8, 0), now, &tz()),
            "Mon 30 Nov 2026"
        );
    }

    #[test]
    fn times_and_durations() {
        assert_eq!(clock(at(2026, 11, 28, 14, 32), &tz()), "14:32");
        assert_eq!(
            full_time(at(2026, 11, 28, 9, 5), &tz()),
            "Sat 28 Nov 2026, 09:05:00"
        );
        assert_eq!(fmt_duration(0), "<1 ms");
        assert_eq!(fmt_duration(16), "16 ms");
        assert_eq!(fmt_duration(1873), "1873 ms");
    }

    #[test]
    fn outcomes_tags_and_places() {
        assert_eq!(outcome_text(&Outcome::Rows(1)), "1 row");
        assert_eq!(outcome_text(&Outcome::Rows(12)), "12 rows");
        assert_eq!(outcome_text(&Outcome::Affected(1)), "1 affected");
        assert_eq!(outcome_text(&Outcome::Plan), "plan");
        assert_eq!(
            outcome_text(&Outcome::Error(
                "\n  column \"oder_id\" does not exist\nLINE 1".into()
            )),
            "column \"oder_id\" does not exist"
        );
        assert_eq!(source_tag(Source::Query), None);
        assert_eq!(source_tag(Source::Explain), Some("Explain"));
        assert_eq!(source_tag(Source::ExplainAnalyze), Some("Explain Analyze"));
        let r = run_of(Outcome::Plan);
        let key = WorktreeKey::new("c1", "shop");
        assert_eq!(place(&r, "Prod", &Scope::Database(key)), None);
        assert_eq!(
            place(&r, "Prod", &Scope::Connection("c1".into())).as_deref(),
            Some("shop")
        );
        assert_eq!(
            place(&r, "Prod", &Scope::All).as_deref(),
            Some("Prod · shop")
        );
    }

    #[test]
    fn preview_collapses_whitespace() {
        assert_eq!(
            preview("SELECT a,\n\t  b\n\nFROM t  "),
            "SELECT a, b FROM t"
        );
    }

    #[test]
    fn preview_caps_long_sql() {
        let long = format!("INSERT INTO t VALUES {}", "(1, 'x'), ".repeat(20_000));
        let p = preview(&long);
        assert_eq!(p.chars().count(), PREVIEW_CHARS + 1);
        assert!(p.ends_with('…'));
    }

    #[test]
    fn time_ranges() {
        let now = at(2026, 11, 28, 10, 0);
        assert_eq!(since_ms(TimeRange::All, now, &tz()), None);
        assert_eq!(
            since_ms(TimeRange::LastHour, now, &tz()),
            Some(now - 3_600_000)
        );
        assert_eq!(
            since_ms(TimeRange::Today, now, &tz()),
            Some(at(2026, 11, 28, 0, 0))
        );
        assert_eq!(
            since_ms(TimeRange::Last7Days, now, &tz()),
            Some(now - 7 * 86_400_000)
        );
        assert_eq!(
            since_ms(TimeRange::Last4Weeks, now, &tz()),
            Some(now - 28 * 86_400_000)
        );
    }

    #[test]
    fn since_never_underflows() {
        assert_eq!(since_ms(TimeRange::Last4Weeks, 1_000, &tz()), Some(0));
    }

    #[test]
    fn menu_labels() {
        assert_eq!(
            ScopeKind::ALL.map(ScopeKind::label),
            ["This database", "This connection", "All"]
        );
        assert_eq!(
            OutcomeFilter::ALL.map(OutcomeFilter::label),
            ["All results", "Succeeded", "Failed"]
        );
        assert_eq!(
            TimeRange::ALL.map(TimeRange::label),
            [
                "All time",
                "Last hour",
                "Today",
                "Last 7 days",
                "Last 4 weeks"
            ]
        );
    }
}
