//! Pure usage snapshot storage and formatting helpers for the bottom usage bar,
//! floating usage popover, and Full-Page Settings.

use std::collections::BTreeMap;

use manta_core::agent::BuiltInAgent;
use manta_core::agent_usage::{AccountUsageSnapshot, UsageStatus, UsageWindow};

use crate::ui::prefs::UsageDisplayMode;

/// In-memory cache of the latest usage telemetry keyed by `(provider, account_id)`.
#[derive(Debug, Clone, Default)]
pub struct UsageStore {
    snapshots: BTreeMap<(BuiltInAgent, String), AccountUsageSnapshot>,
    pub refreshing: bool,
    pub last_refreshed_secs: Option<i64>,
}

impl UsageStore {
    pub fn upsert(&mut self, snap: AccountUsageSnapshot) {
        self.last_refreshed_secs = Some(snap.fetched_at_secs);
        self.snapshots
            .insert((snap.provider, snap.account_id.clone()), snap);
    }

    pub fn replace_all(&mut self, snaps: Vec<AccountUsageSnapshot>, refreshed_at_secs: i64) {
        for snap in snaps {
            self.snapshots
                .insert((snap.provider, snap.account_id.clone()), snap);
        }
        self.refreshing = false;
        self.last_refreshed_secs = Some(refreshed_at_secs);
    }

    pub fn get(&self, provider: BuiltInAgent, account_id: &str) -> Option<&AccountUsageSnapshot> {
        self.snapshots.get(&(provider, account_id.to_string()))
    }
}

/// Converts a `used_percent` (`0..=100`) according to `Used` vs `Remaining` mode.
pub fn displayed_percent(used_percent: u8, mode: UsageDisplayMode) -> u8 {
    let clamped = used_percent.min(100);
    match mode {
        UsageDisplayMode::Used => clamped,
        UsageDisplayMode::Remaining => 100 - clamped,
    }
}

/// Returns `true` when consumption is at or above the warning threshold (`>= 80%` used).
pub const fn is_warning_usage(used_percent: u8) -> bool {
    used_percent >= 80
}

/// Fill fraction (`0.0..=1.0`) for inline progress bars.
pub fn bar_fill_fraction(window: &UsageWindow, mode: UsageDisplayMode) -> Option<f32> {
    window
        .used_percent
        .map(|u| f32::from(displayed_percent(u, mode)) / 100.0)
}

/// Formats token counts compactly (e.g. `850`, `42k`, `1.4M`).
pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        if tokens >= 10_000 {
            format!("{}k", tokens / 1_000)
        } else {
            format!("{:.1}k", tokens as f64 / 1_000.0)
        }
    } else {
        tokens.to_string()
    }
}

/// Compact value string for a single window (e.g. `"47%"` or `"42k tok"`).
pub fn format_window_value(window: &UsageWindow, mode: UsageDisplayMode) -> String {
    if let Some(used) = window.used_percent {
        format!("{}%", displayed_percent(used, mode))
    } else if let Some(tokens) = window.local_tokens {
        format!("{} tok", format_compact_tokens(tokens))
    } else {
        "—".to_string()
    }
}

/// Compact one-line summary for an account pill or status bar segment.
pub fn format_snapshot_compact(snap: &AccountUsageSnapshot, mode: UsageDisplayMode) -> String {
    match &snap.status {
        UsageStatus::Ready | UsageStatus::LocalActivityOnly => {
            if snap.windows.is_empty() {
                return "No data".to_string();
            }
            snap.windows
                .iter()
                .map(|w| {
                    let val = format_window_value(w, mode);
                    format!("{} {}", w.label, val)
                })
                .collect::<Vec<_>>()
                .join(" · ")
        }
        UsageStatus::NotSignedIn => "Not signed in".to_string(),
        UsageStatus::Unavailable(reason) => reason.clone(),
    }
}

/// Picks the headline metric badge shown on a Settings agent row (e.g. `"60%"` or `"42k"`).
pub fn headline_metric_badge(snap: &AccountUsageSnapshot, mode: UsageDisplayMode) -> Option<String> {
    if !matches!(snap.status, UsageStatus::Ready | UsageStatus::LocalActivityOnly) {
        return None;
    }
    // Prefer a weekly percentage window if present, else highest percentage, else first local token window.
    if let Some(wk) = snap
        .windows
        .iter()
        .find(|w| w.used_percent.is_some() && w.id.contains("week"))
    {
        return Some(format_window_value(wk, mode));
    }
    if let Some(max_pct) = snap
        .windows
        .iter()
        .filter_map(|w| w.used_percent)
        .max()
    {
        return Some(format!("{}%", displayed_percent(max_pct, mode)));
    }
    snap.windows
        .first()
        .and_then(|w| w.local_tokens)
        .map(format_compact_tokens)
}

/// Picks the earliest non-empty reset text across windows (e.g. `"Resets in 3h 47m"`).
pub fn snapshot_reset_caption(snap: &AccountUsageSnapshot) -> Option<String> {
    snap.windows
        .iter()
        .filter_map(|w| w.reset_short.as_deref())
        .next()
        .map(|short| format!("Resets in {short}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_window(id: &str, label: &str, used: Option<u8>, tokens: Option<u64>) -> UsageWindow {
        UsageWindow {
            id: id.into(),
            label: label.into(),
            used_percent: used,
            resets_at_secs: None,
            reset_short: Some("3h 47m".into()),
            local_tokens: tokens,
            local_messages: None,
        }
    }

    #[test]
    fn displayed_percent_clamps_and_inverts_for_remaining() {
        assert_eq!(displayed_percent(47, UsageDisplayMode::Used), 47);
        assert_eq!(displayed_percent(47, UsageDisplayMode::Remaining), 53);
        assert_eq!(displayed_percent(150, UsageDisplayMode::Remaining), 0);
        assert!(is_warning_usage(80));
        assert!(!is_warning_usage(79));
    }

    #[test]
    fn formats_compact_tokens_and_snapshot_summaries() {
        assert_eq!(format_compact_tokens(850), "850");
        assert_eq!(format_compact_tokens(4_500), "4.5k");
        assert_eq!(format_compact_tokens(42_100), "42k");
        assert_eq!(format_compact_tokens(1_450_000), "1.4M");

        let snap = AccountUsageSnapshot {
            provider: BuiltInAgent::Codex,
            account_id: "system".into(),
            status: UsageStatus::Ready,
            windows: vec![
                sample_window("5h", "5h", Some(12), None),
                sample_window("weekly", "wk", Some(60), None),
            ],
            fetched_at_secs: 1000,
        };
        assert_eq!(
            format_snapshot_compact(&snap, UsageDisplayMode::Used),
            "5h 12% · wk 60%"
        );
        assert_eq!(
            format_snapshot_compact(&snap, UsageDisplayMode::Remaining),
            "5h 88% · wk 40%"
        );
        assert_eq!(
            headline_metric_badge(&snap, UsageDisplayMode::Used).as_deref(),
            Some("60%")
        );
        assert_eq!(
            snapshot_reset_caption(&snap).as_deref(),
            Some("Resets in 3h 47m")
        );
    }
}
