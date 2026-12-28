//! GPUI-free local Query Insights: normalizes SQL literals into query fingerprints, aggregates
//! slowest / most-failing / most-frequent queries from local `HistoryStore` runs, and compares
//! the active time window against the immediately preceding window.

use crate::i18n::tr;
use std::collections::HashMap;

use super::{Outcome, Run};

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;

/// Time window analyzed by Query Insights (with a matching preceding period for comparison).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InsightsWindow {
    Last24h,
    #[default]
    Last7d,
    Last30d,
    AllTime,
}

impl InsightsWindow {
    pub const ALL: [Self; 4] = [Self::Last24h, Self::Last7d, Self::Last30d, Self::AllTime];

    pub fn label(self) -> &'static str {
        match self {
            Self::Last24h => tr("24h vs prev 24h"),
            Self::Last7d => tr("7d vs prev 7d"),
            Self::Last30d => tr("30d vs prev 30d"),
            Self::AllTime => tr("All time"),
        }
    }

    pub fn duration_ms(self) -> Option<u64> {
        match self {
            Self::Last24h => Some(DAY_MS),
            Self::Last7d => Some(7 * DAY_MS),
            Self::Last30d => Some(30 * DAY_MS),
            Self::AllTime => None,
        }
    }

    /// Earliest `at_ms` needed from `HistoryStore` to cover both the current and previous windows.
    pub fn fetch_since_ms(self, now_ms: u64) -> Option<u64> {
        self.duration_ms()
            .map(|d| now_ms.saturating_sub(d.saturating_mul(2)))
    }
}

/// Ranking dimension for grouped query fingerprints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InsightsSort {
    #[default]
    Slowest,
    TotalTime,
    MostErrors,
    MostFrequent,
}

impl InsightsSort {
    pub const ALL: [Self; 4] = [
        Self::Slowest,
        Self::TotalTime,
        Self::MostErrors,
        Self::MostFrequent,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Slowest => tr("Slowest (P95)"),
            Self::TotalTime => tr("Total time"),
            Self::MostErrors => tr("Most errors"),
            Self::MostFrequent => tr("Most frequent"),
        }
    }
}

/// Normalizes a SQL statement into a grouping fingerprint by stripping comments, replacing string
/// and numeric literals with `?`, collapsing `IN (?, ?, ...)` lists to `IN (?)`, and normalizing
/// whitespace. Quoted identifiers (`"..."`, `` `...` ``) are preserved.
pub fn normalize_sql(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut raw = String::with_capacity(sql.len());

    while i < len {
        let b = bytes[i];
        // Line comment `-- ...`
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            raw.push(' ');
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            raw.push(' ');
            continue;
        }
        // Single-quoted string literal `'...'` (with `''` escapes)
        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            raw.push('?');
            continue;
        }
        // Quoted identifiers `"..."` or `` `...` `` kept verbatim.
        if b == b'"' || b == b'`' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == quote {
                    if i + 1 < len && bytes[i + 1] == quote {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            raw.push_str(&sql[start..i]);
            continue;
        }
        // Numeric literal when not preceded by an identifier character.
        let prev_is_ident = i > 0 && is_ident_char(bytes[i - 1]);
        if !prev_is_ident && b.is_ascii_digit() {
            if b == b'0' && i + 1 < len && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                while i < len && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
            } else {
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i < len && bytes[i] == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
                    let save = i;
                    i += 1;
                    if i < len && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    if i < len && bytes[i].is_ascii_digit() {
                        while i < len && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    } else {
                        i = save;
                    }
                }
            }
            raw.push('?');
            continue;
        }
        // UTF-8 safe single character advance.
        let ch = sql[i..].chars().next().unwrap();
        raw.push(ch);
        i += ch.len_utf8();
    }

    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_end_matches(';').trim();
    collapse_in_lists(trimmed)
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Collapses `(?, ?, ...)` sequences (any number of comma-separated `?` placeholders) into `(?)`.
fn collapse_in_lists(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if bytes[i] == b'(' {
            let mut j = i + 1;
            let mut count = 0usize;
            let mut valid = true;
            loop {
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len && bytes[j] == b'?' {
                    count += 1;
                    j += 1;
                } else {
                    valid = false;
                    break;
                }
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len && bytes[j] == b',' {
                    j += 1;
                    continue;
                }
                if j < len && bytes[j] == b')' {
                    j += 1;
                    break;
                }
                valid = false;
                break;
            }
            if valid && count >= 2 {
                out.push_str("(?)");
                i = j;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Summary statistics for one time period.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeriodStats {
    pub total_runs: u64,
    pub error_runs: u64,
    pub avg_ms: f64,
    pub p95_ms: u64,
    pub total_ms: u64,
    pub unique_queries: usize,
}

impl PeriodStats {
    pub fn error_rate_pct(&self) -> f64 {
        if self.total_runs == 0 {
            0.0
        } else {
            (self.error_runs as f64 / self.total_runs as f64) * 100.0
        }
    }
}

/// One normalized query template aggregated over the active window.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryGroup {
    pub fingerprint: String,
    /// Most recent concrete SQL text in this group (loaded into the editor on click).
    pub sample_sql: String,
    pub run_count: u64,
    pub error_count: u64,
    pub last_error: Option<String>,
    pub avg_ms: f64,
    pub p95_ms: u64,
    pub max_ms: u64,
    pub total_ms: u64,
    pub last_at_ms: u64,
    pub prev_run_count: Option<u64>,
    pub prev_avg_ms: Option<f64>,
}

impl QueryGroup {
    pub fn error_rate_pct(&self) -> f64 {
        if self.run_count == 0 {
            0.0
        } else {
            (self.error_count as f64 / self.run_count as f64) * 100.0
        }
    }

    /// Relative change in `avg_ms` vs previous period, returning `None` if no previous data or
    /// within the 15% noise band.
    pub fn avg_ms_change_pct(&self) -> Option<i64> {
        let prev = self.prev_avg_ms.filter(|p| *p > 0.0)?;
        let ratio = (self.avg_ms - prev) / prev;
        (ratio.abs() >= 0.15).then(|| (ratio * 100.0).round() as i64)
    }
}

/// Full Query Insights report computed from local history runs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueryInsights {
    pub window: InsightsWindow,
    pub current: PeriodStats,
    pub previous: Option<PeriodStats>,
    pub groups: Vec<QueryGroup>,
}

/// Nearest-rank 95th percentile on a sorted slice of durations.
pub fn percentile_p95(sorted: &[u64]) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

struct GroupAcc {
    fingerprint: String,
    sample_sql: String,
    last_at_ms: u64,
    run_count: u64,
    error_count: u64,
    last_error: Option<(u64, String)>,
    durations: Vec<u64>,
    total_ms: u64,
}

fn summarize_runs(runs: &[&Run]) -> (PeriodStats, HashMap<String, GroupAcc>) {
    let mut all_durations = Vec::with_capacity(runs.len());
    let mut total_ms = 0u64;
    let mut error_runs = 0u64;
    let mut map: HashMap<String, GroupAcc> = HashMap::new();

    for run in runs {
        let fp = normalize_sql(&run.sql);
        if fp.is_empty() {
            continue;
        }
        let key = fp.to_ascii_lowercase();
        let is_err = matches!(run.outcome, Outcome::Error(_));
        if is_err {
            error_runs += 1;
        }
        total_ms = total_ms.saturating_add(run.duration_ms);
        all_durations.push(run.duration_ms);

        let entry = map.entry(key).or_insert_with(|| GroupAcc {
            fingerprint: fp,
            sample_sql: run.sql.clone(),
            last_at_ms: run.at_ms,
            run_count: 0,
            error_count: 0,
            last_error: None,
            durations: Vec::new(),
            total_ms: 0,
        });
        entry.run_count += 1;
        entry.total_ms = entry.total_ms.saturating_add(run.duration_ms);
        entry.durations.push(run.duration_ms);
        if run.at_ms >= entry.last_at_ms {
            entry.last_at_ms = run.at_ms;
            entry.sample_sql = run.sql.clone();
        }
        if let Outcome::Error(msg) = &run.outcome {
            entry.error_count += 1;
            let replace = entry
                .last_error
                .as_ref()
                .is_none_or(|(t, _)| run.at_ms >= *t);
            if replace {
                entry.last_error = Some((run.at_ms, msg.clone()));
            }
        }
    }

    all_durations.sort_unstable();
    let total_runs = all_durations.len() as u64;
    let stats = PeriodStats {
        total_runs,
        error_runs,
        avg_ms: if total_runs == 0 {
            0.0
        } else {
            total_ms as f64 / total_runs as f64
        },
        p95_ms: percentile_p95(&all_durations),
        total_ms,
        unique_queries: map.len(),
    };
    (stats, map)
}

/// Computes Query Insights over `runs` at `now_ms`, partitioning them into the active window and
/// (when `window != AllTime`) the preceding window of equal length.
pub fn compute_insights(
    runs: &[Run],
    window: InsightsWindow,
    sort: InsightsSort,
    now_ms: u64,
) -> QueryInsights {
    let (cur_runs, prev_runs): (Vec<&Run>, Option<Vec<&Run>>) = match window.duration_ms() {
        Some(dur) => {
            let cur_start = now_ms.saturating_sub(dur);
            let prev_start = cur_start.saturating_sub(dur);
            let mut cur = Vec::new();
            let mut prev = Vec::new();
            for r in runs {
                if r.at_ms >= cur_start {
                    cur.push(r);
                } else if r.at_ms >= prev_start {
                    prev.push(r);
                }
            }
            (cur, Some(prev))
        }
        None => (runs.iter().collect(), None),
    };

    let (current, cur_map) = summarize_runs(&cur_runs);
    let (previous, prev_map) = match prev_runs {
        Some(pr) => {
            let (ps, pm) = summarize_runs(&pr);
            (Some(ps), Some(pm))
        }
        None => (None, None),
    };

    let mut groups: Vec<QueryGroup> = cur_map
        .into_iter()
        .map(|(key, mut acc)| {
            acc.durations.sort_unstable();
            let avg_ms = if acc.run_count == 0 {
                0.0
            } else {
                acc.total_ms as f64 / acc.run_count as f64
            };
            let max_ms = acc.durations.last().copied().unwrap_or(0);
            let p95_ms = percentile_p95(&acc.durations);
            let (prev_run_count, prev_avg_ms) = prev_map
                .as_ref()
                .and_then(|m| m.get(&key))
                .map(|p| {
                    let pa = if p.run_count == 0 {
                        0.0
                    } else {
                        p.total_ms as f64 / p.run_count as f64
                    };
                    (Some(p.run_count), Some(pa))
                })
                .unwrap_or((None, None));
            QueryGroup {
                fingerprint: acc.fingerprint,
                sample_sql: acc.sample_sql,
                run_count: acc.run_count,
                error_count: acc.error_count,
                last_error: acc.last_error.map(|(_, m)| m),
                avg_ms,
                p95_ms,
                max_ms,
                total_ms: acc.total_ms,
                last_at_ms: acc.last_at_ms,
                prev_run_count,
                prev_avg_ms,
            }
        })
        .collect();

    sort_groups(&mut groups, sort);

    QueryInsights {
        window,
        current,
        previous,
        groups,
    }
}

/// Re-sorts `groups` in place by `sort`.
pub fn sort_groups(groups: &mut [QueryGroup], sort: InsightsSort) {
    groups.sort_by(|a, b| match sort {
        InsightsSort::Slowest => b
            .p95_ms
            .cmp(&a.p95_ms)
            .then_with(|| b.avg_ms.total_cmp(&a.avg_ms))
            .then_with(|| b.run_count.cmp(&a.run_count)),
        InsightsSort::TotalTime => b
            .total_ms
            .cmp(&a.total_ms)
            .then_with(|| b.run_count.cmp(&a.run_count)),
        InsightsSort::MostErrors => b
            .error_count
            .cmp(&a.error_count)
            .then_with(|| b.error_rate_pct().total_cmp(&a.error_rate_pct()))
            .then_with(|| b.run_count.cmp(&a.run_count)),
        InsightsSort::MostFrequent => b
            .run_count
            .cmp(&a.run_count)
            .then_with(|| b.total_ms.cmp(&a.total_ms)),
    });
}

/// Formats a period-over-period percentage badge (returns `None` if baseline is 0 or delta < 15%).
pub fn fmt_period_delta_pct(prev: f64, cur: f64) -> Option<(String, bool)> {
    if prev <= 0.0 {
        return None;
    }
    let ratio = (cur - prev) / prev;
    if ratio.abs() < 0.15 {
        return None;
    }
    let pct = (ratio * 100.0).round() as i64;
    let text = if pct > 0 {
        format!("+{pct}%")
    } else {
        format!("{pct}%")
    };
    Some((text, pct > 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::Source;

    fn run(id: i64, sql: &str, at_ms: u64, duration_ms: u64, outcome: Outcome) -> Run {
        Run {
            id,
            connection_id: "c1".into(),
            connection_name: "local".into(),
            database: "app".into(),
            source: Source::Query,
            sql: sql.into(),
            at_ms,
            duration_ms,
            outcome,
        }
    }

    #[test]
    fn normalize_sql_groups_literals_comments_and_in_lists() {
        assert_eq!(
            normalize_sql("SELECT * FROM users WHERE id = 42 AND email = 'a@b.com';"),
            "SELECT * FROM users WHERE id = ? AND email = ?"
        );
        assert_eq!(
            normalize_sql(
                "-- fetch batch\nSELECT col2, \"table1\" FROM orders WHERE id IN (1, 2, 3, 4) /* ok */"
            ),
            "SELECT col2, \"table1\" FROM orders WHERE id IN (?)"
        );
        // Escaped single quotes inside string literal.
        assert_eq!(
            normalize_sql("SELECT * FROM notes WHERE body = 'it''s fine' AND score >= 3.14"),
            "SELECT * FROM notes WHERE body = ? AND score >= ?"
        );
    }

    #[test]
    fn insights_aggregates_and_compares_two_periods() {
        let now = 10 * DAY_MS;
        let runs = vec![
            // Current 24h window: slow query x2 (one error), fast query x3.
            run(1, "SELECT * FROM users WHERE id = 1", now - HOUR_MS, 200, Outcome::Rows(1)),
            run(2, "SELECT * FROM users WHERE id = 2", now - 2 * HOUR_MS, 400, Outcome::Error("timeout".into())),
            run(3, "SELECT count(*) FROM orders", now - HOUR_MS, 10, Outcome::Rows(1)),
            run(4, "SELECT count(*) FROM orders", now - 3 * HOUR_MS, 12, Outcome::Rows(1)),
            run(5, "SELECT count(*) FROM orders", now - 4 * HOUR_MS, 14, Outcome::Rows(1)),
            // Previous 24h window: users query was 100 ms avg.
            run(6, "SELECT * FROM users WHERE id = 99", now - 30 * HOUR_MS, 100, Outcome::Rows(1)),
        ];

        let report = compute_insights(&runs, InsightsWindow::Last24h, InsightsSort::Slowest, now);
        assert_eq!(report.current.total_runs, 5);
        assert_eq!(report.current.error_runs, 1);
        assert_eq!(report.current.unique_queries, 2);
        assert_eq!(report.previous.as_ref().unwrap().total_runs, 1);

        // Slowest first: users query (avg 300ms vs prev 100ms = +200%).
        let first = &report.groups[0];
        assert_eq!(first.fingerprint, "SELECT * FROM users WHERE id = ?");
        assert_eq!(first.run_count, 2);
        assert_eq!(first.error_count, 1);
        assert_eq!(first.last_error.as_deref(), Some("timeout"));
        assert_eq!(first.avg_ms_change_pct(), Some(200));
        assert_eq!(first.sample_sql, "SELECT * FROM users WHERE id = 1");

        // Sort by MostFrequent puts orders query first.
        let mut by_freq = report.groups.clone();
        sort_groups(&mut by_freq, InsightsSort::MostFrequent);
        assert_eq!(by_freq[0].fingerprint, "SELECT count(*) FROM orders");
        assert_eq!(by_freq[0].run_count, 3);
    }

    #[test]
    fn percentile_p95_handles_empty_and_small_slices() {
        assert_eq!(percentile_p95(&[]), 0);
        assert_eq!(percentile_p95(&[42]), 42);
        let vals: Vec<u64> = (1..=20).collect();
        assert_eq!(percentile_p95(&vals), 19);
    }
}
