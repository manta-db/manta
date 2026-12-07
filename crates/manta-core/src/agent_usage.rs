//! Cross-platform usage and rate-limit telemetry collectors for CLI coding agents.
//!
//! Uses only sanctioned local CLI outputs (`agy usage --json`) and local user-owned session logs
//! (`<codex_home>/sessions/**/*.jsonl`, `<claude_dir>/projects/**/*.jsonl`). Never makes
//! undocumented network calls or panics on malformed/missing files.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::BuiltInAgent;

const CLI_TIMEOUT: Duration = Duration::from_secs(12);
const FIVE_HOURS_SECS: i64 = 5 * 3600;
const SEVEN_DAYS_SECS: i64 = 7 * 86_400;
const MAX_JSONL_FILES: usize = 256;

/// A single rolling quota or local activity window (e.g. `5h`, `wk`, `Gemini 5h`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub id: String,
    pub label: String,
    /// Percentage used (`0..=100`) when the provider reports a quota cap.
    pub used_percent: Option<u8>,
    /// Unix epoch seconds when this window resets, if known.
    pub resets_at_secs: Option<i64>,
    /// Compact human relative reset time (e.g. `"3h 47m"`, `"3d 2h"`).
    pub reset_short: Option<String>,
    /// Aggregated local tokens when derived from local session logs.
    pub local_tokens: Option<u64>,
    /// Aggregated local message/turn count when derived from local session logs.
    pub local_messages: Option<u32>,
}

/// Collection outcome for one `(provider, account_id)` pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsageStatus {
    /// Percentage rate-limit windows are available.
    Ready,
    /// Only local 5h/7d token & message activity is available (no server-side % cap).
    LocalActivityOnly,
    /// Profile directory has no auth or session artifacts yet.
    NotSignedIn,
    /// CLI not installed, timed out, or provider exposes no local usage feed.
    Unavailable(String),
}

/// Telemetry snapshot for one `(provider, account_id)` pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUsageSnapshot {
    pub provider: BuiltInAgent,
    pub account_id: String,
    pub status: UsageStatus,
    pub windows: Vec<UsageWindow>,
    pub fetched_at_secs: i64,
}

/// Current UTC Unix timestamp in seconds.
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Parses an RFC3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|+HH:MM|-HH:MM)`) into UTC Unix secs.
/// Pure `std` implementation to avoid adding date/time crates to `manta-core`.
pub fn parse_rfc3339_utc_secs(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i64 = std::str::from_utf8(&b[0..4]).ok()?.parse().ok()?;
    let month: u32 = std::str::from_utf8(&b[5..7]).ok()?.parse().ok()?;
    let day: u32 = std::str::from_utf8(&b[8..10]).ok()?.parse().ok()?;
    let hour: i64 = std::str::from_utf8(&b[11..13]).ok()?.parse().ok()?;
    let min: i64 = std::str::from_utf8(&b[14..16]).ok()?.parse().ok()?;
    let sec: i64 = std::str::from_utf8(&b[17..19]).ok()?.parse().ok()?;

    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    let mut idx = 19;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
    }
    let tz_offset_secs: i64 = if idx < b.len() && matches!(b[idx], b'Z' | b'z') {
        0
    } else if idx + 6 <= b.len() && matches!(b[idx], b'+' | b'-') && b[idx + 3] == b':' {
        let sign = if b[idx] == b'+' { 1 } else { -1 };
        let th: i64 = std::str::from_utf8(&b[idx + 1..idx + 3]).ok()?.parse().ok()?;
        let tm: i64 = std::str::from_utf8(&b[idx + 4..idx + 6]).ok()?.parse().ok()?;
        sign * (th * 3600 + tm * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_secs)
}

/// Howard Hinnant's civil-date to days-since-1970-01-01 algorithm.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Formats a future reset timestamp relative to `now_secs` (e.g. `"47m"`, `"3h 47m"`, `"3d 2h"`).
pub fn format_relative_reset(resets_at_secs: i64, now_secs: i64) -> String {
    let delta = resets_at_secs.saturating_sub(now_secs);
    if delta <= 0 {
        return "now".to_string();
    }
    if delta < 60 {
        return "<1m".to_string();
    }
    let total_mins = delta / 60;
    if total_mins < 60 {
        return format!("{total_mins}m");
    }
    let total_hours = total_mins / 60;
    let rem_mins = total_mins % 60;
    if total_hours < 24 {
        if rem_mins == 0 {
            format!("{total_hours}h")
        } else {
            format!("{total_hours}h {rem_mins}m")
        }
    } else {
        let days = total_hours / 24;
        let rem_hours = total_hours % 24;
        if rem_hours == 0 {
            format!("{days}d")
        } else {
            format!("{days}d {rem_hours}h")
        }
    }
}

/// Parses the JSON output of `agy usage --json`.
pub fn parse_agy_usage_json(raw: &str, account_id: &str, now_secs: i64) -> AccountUsageSnapshot {
    let parsed: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            return AccountUsageSnapshot {
                provider: BuiltInAgent::Antigravity,
                account_id: account_id.to_string(),
                status: UsageStatus::Unavailable(format!("Invalid agy usage JSON: {e}")),
                windows: Vec::new(),
                fetched_at_secs: now_secs,
            };
        }
    };

    let groups = parsed
        .pointer("/command/data/groups")
        .or_else(|| parsed.pointer("/data/groups"))
        .or_else(|| parsed.get("groups"))
        .and_then(|v| v.as_array());

    let Some(groups) = groups else {
        return AccountUsageSnapshot {
            provider: BuiltInAgent::Antigravity,
            account_id: account_id.to_string(),
            status: UsageStatus::NotSignedIn,
            windows: Vec::new(),
            fetched_at_secs: now_secs,
        };
    };

    let mut windows = Vec::new();
    for group in groups {
        let group_name = group
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Models");
        let Some(gw) = group
            .get("buckets")
            .or_else(|| group.get("windows"))
            .and_then(|v| v.as_array())
        else {
            continue;
        };
        let mut group_windows = Vec::new();
        for w in gw {
            let id = w
                .get("id")
                .or_else(|| w.get("window_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("window")
                .to_string();
            let remaining = w
                .get("remaining_fraction")
                .or_else(|| w.get("remainingFraction"))
                .and_then(|v| v.as_f64());
            let used_pct = remaining
                .map(|rem| ((1.0 - rem).clamp(0.0, 1.0) * 100.0).round() as u8)
                .or_else(|| {
                    w.get("used_percent")
                        .and_then(|v| v.as_f64())
                        .map(|p| p.clamp(0.0, 100.0).round() as u8)
                });
            let resets_at_secs = w
                .get("reset_time")
                .or_else(|| w.get("resetTime"))
                .and_then(|v| v.as_str())
                .and_then(parse_rfc3339_utc_secs)
                // Ignore epoch-0 sentinel (`1970-01-01T00:00:00Z`) returned for untouched buckets.
                .filter(|&ts| ts > 0);
            let reset_short = resets_at_secs.map(|ts| format_relative_reset(ts, now_secs));
            let label = agy_window_label(&id, group_name);
            group_windows.push(UsageWindow {
                id,
                label,
                used_percent: used_pct,
                resets_at_secs,
                reset_short,
                local_tokens: None,
                local_messages: None,
            });
        }
        // Order shorter window (`5h`) ahead of `weekly` inside each group for clean 2-col pairing.
        group_windows.sort_by_key(|w| if w.id.contains("5h") { 0u8 } else { 1u8 });
        windows.extend(group_windows);
    }

    let status = if windows.is_empty() {
        UsageStatus::NotSignedIn
    } else {
        UsageStatus::Ready
    };

    AccountUsageSnapshot {
        provider: BuiltInAgent::Antigravity,
        account_id: account_id.to_string(),
        status,
        windows,
        fetched_at_secs: now_secs,
    }
}

fn agy_window_label(window_id: &str, group_name: &str) -> String {
    match window_id {
        "gemini-5h" => "Gemini 5h".to_string(),
        "gemini-weekly" => "Gemini wk".to_string(),
        "3p-5h" => "Claude/GPT 5h".to_string(),
        "3p-weekly" => "Claude/GPT wk".to_string(),
        other => {
            let short_group = if group_name.to_ascii_lowercase().contains("gemini") {
                "Gemini"
            } else if group_name.to_ascii_lowercase().contains("claude")
                || group_name.to_ascii_lowercase().contains("gpt")
            {
                "Claude/GPT"
            } else {
                group_name
            };
            format!("{short_group} {other}")
        }
    }
}

/// Invokes `<binary> usage --json` with a bounded timeout and parses its output.
pub fn collect_agy_usage(
    binary: &Path,
    account_id: &str,
    isolation_env: &[(String, String)],
    now_secs: i64,
) -> AccountUsageSnapshot {
    let mut cmd = Command::new(binary);
    cmd.args(["usage", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in isolation_env {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return AccountUsageSnapshot {
                provider: BuiltInAgent::Antigravity,
                account_id: account_id.to_string(),
                status: UsageStatus::Unavailable(format!("Cannot run agy: {e}")),
                windows: Vec::new(),
                fetched_at_secs: now_secs,
            };
        }
    };

    let deadline = Instant::now() + CLI_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return AccountUsageSnapshot {
                        provider: BuiltInAgent::Antigravity,
                        account_id: account_id.to_string(),
                        status: UsageStatus::Unavailable("agy usage timed out".into()),
                        windows: Vec::new(),
                        fetched_at_secs: now_secs,
                    };
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                return AccountUsageSnapshot {
                    provider: BuiltInAgent::Antigravity,
                    account_id: account_id.to_string(),
                    status: UsageStatus::Unavailable(format!("agy wait failed: {e}")),
                    windows: Vec::new(),
                    fetched_at_secs: now_secs,
                };
            }
        }
    }

    match child.wait_with_output() {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            parse_agy_usage_json(&stdout, account_id, now_secs)
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let msg = if stderr.is_empty() {
                format!("agy usage exited with {}", out.status)
            } else {
                stderr.lines().next().unwrap_or("agy usage failed").to_string()
            };
            let status = if msg.to_ascii_lowercase().contains("sign in")
                || msg.to_ascii_lowercase().contains("not authenticated")
                || msg.to_ascii_lowercase().contains("login")
            {
                UsageStatus::NotSignedIn
            } else {
                UsageStatus::Unavailable(msg)
            };
            AccountUsageSnapshot {
                provider: BuiltInAgent::Antigravity,
                account_id: account_id.to_string(),
                status,
                windows: Vec::new(),
                fetched_at_secs: now_secs,
            }
        }
        Err(e) => AccountUsageSnapshot {
            provider: BuiltInAgent::Antigravity,
            account_id: account_id.to_string(),
            status: UsageStatus::Unavailable(format!("Cannot read agy output: {e}")),
            windows: Vec::new(),
            fetched_at_secs: now_secs,
        },
    }
}

/// Collects Codex rate-limit windows (or local token activity fallback) from `<codex_home>/sessions`.
pub fn collect_codex_usage_from_dir(
    codex_home: &Path,
    account_id: &str,
    now_secs: i64,
) -> AccountUsageSnapshot {
    let sessions_dir = codex_home.join("sessions");
    if !sessions_dir.is_dir() {
        return AccountUsageSnapshot {
            provider: BuiltInAgent::Codex,
            account_id: account_id.to_string(),
            status: UsageStatus::NotSignedIn,
            windows: Vec::new(),
            fetched_at_secs: now_secs,
        };
    }

    let files = collect_recent_jsonl_files(&sessions_dir, 20);
    if files.is_empty() {
        return AccountUsageSnapshot {
            provider: BuiltInAgent::Codex,
            account_id: account_id.to_string(),
            status: UsageStatus::NotSignedIn,
            windows: Vec::new(),
            fetched_at_secs: now_secs,
        };
    }

    // Look for the newest rate_limits snapshot across the most recent Codex JSONL files.
    let mut best_windows: Option<Vec<UsageWindow>> = None;
    let mut best_ts: i64 = i64::MIN;
    let mut tok_5h: u64 = 0;
    let mut tok_7d: u64 = 0;
    let mut msg_5h: u32 = 0;
    let mut msg_7d: u32 = 0;

    for file_path in files {
        let Ok(file) = File::open(&file_path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.contains("token_count") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let payload = v.get("payload").unwrap_or(&v);
            if payload.get("type").and_then(|t| t.as_str()) != Some("token_count") {
                continue;
            }
            let entry_ts = v
                .get("timestamp")
                .and_then(|t| t.as_str())
                .and_then(parse_rfc3339_utc_secs)
                .unwrap_or(now_secs);

            if let Some(rl) = payload.get("rate_limits").and_then(|r| r.as_object())
                && entry_ts >= best_ts
            {
                let mut wins = Vec::new();
                if let Some(primary) = rl.get("primary").and_then(|p| p.as_object()) {
                    wins.push(parse_codex_rl_window("5h", "5h", primary, now_secs));
                }
                if let Some(secondary) = rl.get("secondary").and_then(|s| s.as_object()) {
                    wins.push(parse_codex_rl_window("weekly", "wk", secondary, now_secs));
                }
                if !wins.is_empty() {
                    best_ts = entry_ts;
                    best_windows = Some(wins);
                }
            }

            if let Some(last_usage) = payload
                .pointer("/info/last_token_usage")
                .and_then(|u| u.as_object())
            {
                let total = last_usage
                    .get("total_tokens")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0);
                if entry_ts >= now_secs - SEVEN_DAYS_SECS {
                    tok_7d = tok_7d.saturating_add(total);
                    msg_7d = msg_7d.saturating_add(1);
                }
                if entry_ts >= now_secs - FIVE_HOURS_SECS {
                    tok_5h = tok_5h.saturating_add(total);
                    msg_5h = msg_5h.saturating_add(1);
                }
            }
        }
    }

    if let Some(windows) = best_windows {
        return AccountUsageSnapshot {
            provider: BuiltInAgent::Codex,
            account_id: account_id.to_string(),
            status: UsageStatus::Ready,
            windows,
            fetched_at_secs: now_secs,
        };
    }

    if tok_7d > 0 || msg_7d > 0 {
        return AccountUsageSnapshot {
            provider: BuiltInAgent::Codex,
            account_id: account_id.to_string(),
            status: UsageStatus::LocalActivityOnly,
            windows: vec![
                UsageWindow {
                    id: "5h".into(),
                    label: "5h".into(),
                    used_percent: None,
                    resets_at_secs: None,
                    reset_short: None,
                    local_tokens: Some(tok_5h),
                    local_messages: Some(msg_5h),
                },
                UsageWindow {
                    id: "weekly".into(),
                    label: "wk".into(),
                    used_percent: None,
                    resets_at_secs: None,
                    reset_short: None,
                    local_tokens: Some(tok_7d),
                    local_messages: Some(msg_7d),
                },
            ],
            fetched_at_secs: now_secs,
        };
    }

    AccountUsageSnapshot {
        provider: BuiltInAgent::Codex,
        account_id: account_id.to_string(),
        status: UsageStatus::Unavailable("No Codex usage recorded yet".into()),
        windows: Vec::new(),
        fetched_at_secs: now_secs,
    }
}

fn parse_codex_rl_window(
    id: &str,
    label: &str,
    obj: &serde_json::Map<String, Value>,
    now_secs: i64,
) -> UsageWindow {
    let used_percent = obj
        .get("used_percent")
        .or_else(|| obj.get("usedPercent"))
        .and_then(|v| v.as_f64())
        .map(|p| p.clamp(0.0, 100.0).round() as u8);
    let resets_at_secs = obj
        .get("resets_at")
        .or_else(|| obj.get("resetsAt"))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(parse_rfc3339_utc_secs))
        });
    let reset_short = resets_at_secs.map(|ts| format_relative_reset(ts, now_secs));
    UsageWindow {
        id: id.to_string(),
        label: label.to_string(),
        used_percent,
        resets_at_secs,
        reset_short,
        local_tokens: None,
        local_messages: None,
    }
}

/// Parses `orca account list --json` output for `provider` (`claude` or `codex`) rate limits.
/// Returns `None` if `orca` has no active rate-limit entry for `provider`.
pub fn parse_orca_rate_limits_json(
    raw: &str,
    provider: BuiltInAgent,
    account_id: &str,
    now_secs: i64,
) -> Option<AccountUsageSnapshot> {
    let key = match provider {
        BuiltInAgent::ClaudeCode => "claude",
        BuiltInAgent::Codex => "codex",
        _ => return None,
    };
    let doc: Value = serde_json::from_str(raw).ok()?;
    let rl = doc
        .pointer(&format!("/result/rateLimits/{key}"))
        .or_else(|| doc.pointer(&format!("/rateLimits/{key}")))
        .and_then(|v| v.as_object())?;
    if rl.get("status").and_then(|s| s.as_str()) != Some("ok") {
        return None;
    }

    let parse_win = |field: &str, id: &str, label: &str| -> Option<UsageWindow> {
        let obj = rl.get(field)?.as_object()?;
        let used = obj
            .get("usedPercent")
            .or_else(|| obj.get("used_percent"))
            .and_then(|v| v.as_f64())
            .map(|p| p.clamp(0.0, 100.0).round() as u8)?;
        let resets_at = obj
            .get("resetsAt")
            .or_else(|| obj.get("resets_at"))
            .and_then(|v| {
                v.as_i64()
                    .map(|n| if n > 10_000_000_000 { n / 1000 } else { n })
                    .or_else(|| v.as_str().and_then(parse_rfc3339_utc_secs))
            })
            .filter(|&ts| ts > 0);
        let expired = resets_at.is_some_and(|ts| ts <= now_secs);
        let effective_used = if expired { 0 } else { used };
        let effective_reset = (!expired).then_some(resets_at).flatten();
        Some(UsageWindow {
            id: id.to_string(),
            label: label.to_string(),
            used_percent: Some(effective_used),
            resets_at_secs: effective_reset,
            reset_short: effective_reset.map(|ts| format_relative_reset(ts, now_secs)),
            local_tokens: None,
            local_messages: None,
        })
    };

    let mut windows = Vec::new();
    if let Some(w) = parse_win("session", "5h", "5h") {
        windows.push(w);
    }
    if let Some(w) = parse_win("weekly", "weekly", "wk") {
        windows.push(w);
    }
    if windows.is_empty() {
        return None;
    }
    let updated_at = rl
        .get("updatedAt")
        .and_then(|v| v.as_i64())
        .map(|n| if n > 10_000_000_000 { n / 1000 } else { n })
        .unwrap_or(now_secs);

    Some(AccountUsageSnapshot {
        provider,
        account_id: account_id.to_string(),
        status: UsageStatus::Ready,
        windows,
        fetched_at_secs: updated_at,
    })
}

/// Optional read-only probe of the documented `orca account list --json` CLI when installed.
/// Silently returns `None` if `orca` is not installed or fails.
fn try_collect_orca_rate_limits(
    provider: BuiltInAgent,
    account_id: &str,
    now_secs: i64,
) -> Option<AccountUsageSnapshot> {
    if account_id != "system" {
        return None;
    }
    let search = crate::agent_detect::AgentSearchEnv::from_process_env();
    let bin = search.find_binary("orca")?;
    let mut cmd = Command::new(bin);
    cmd.args(["account", "list", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_orca_rate_limits_json(&stdout, provider, account_id, now_secs)
}

/// Aggregates Claude Code's local 5h and 7d activity from `<claude_dir>/projects/**/*.jsonl`.
pub fn collect_claude_usage_from_dir(
    claude_dir: &Path,
    account_id: &str,
    now_secs: i64,
) -> AccountUsageSnapshot {
    let projects_dir = claude_dir.join("projects");
    if !projects_dir.is_dir() {
        return AccountUsageSnapshot {
            provider: BuiltInAgent::ClaudeCode,
            account_id: account_id.to_string(),
            status: UsageStatus::NotSignedIn,
            windows: Vec::new(),
            fetched_at_secs: now_secs,
        };
    }

    let files = collect_recent_jsonl_files(&projects_dir, MAX_JSONL_FILES);
    if files.is_empty() {
        return AccountUsageSnapshot {
            provider: BuiltInAgent::ClaudeCode,
            account_id: account_id.to_string(),
            status: UsageStatus::NotSignedIn,
            windows: Vec::new(),
            fetched_at_secs: now_secs,
        };
    }

    let cutoff_5h = now_secs - FIVE_HOURS_SECS;
    let cutoff_7d = now_secs - SEVEN_DAYS_SECS;
    // Deduplicate streaming JSONL chunks by `requestId` / `message.id` so each API turn is counted
    // once using its final usage totals (direct input + output + cache creation; excludes cached
    // prompt re-reads which otherwise inflate counts by 20-40x).
    let mut by_request: HashMap<String, (i64, u64)> = HashMap::new();
    let mut anon_counter: u64 = 0;

    for file_path in files {
        // Skip files unmodified for > 7 days to keep scanning fast.
        if let Ok(meta) = std::fs::metadata(&file_path)
            && let Ok(mtime) = meta.modified()
            && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
            && (dur.as_secs() as i64) < cutoff_7d
        {
            continue;
        }
        let Ok(file) = File::open(&file_path) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() || !trimmed.contains("\"usage\"") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let Some(ts) = v
                .get("timestamp")
                .and_then(|t| t.as_str())
                .and_then(parse_rfc3339_utc_secs)
            else {
                continue;
            };
            if ts < cutoff_7d {
                continue;
            }
            let Some(usage) = v.pointer("/message/usage").and_then(|u| u.as_object()) else {
                continue;
            };
            let direct_tokens = usage.get("input_tokens").and_then(|n| n.as_u64()).unwrap_or(0)
                + usage.get("output_tokens").and_then(|n| n.as_u64()).unwrap_or(0)
                + usage
                    .get("cache_creation_input_tokens")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0);

            let req_key = v
                .get("requestId")
                .and_then(|r| r.as_str())
                .or_else(|| v.pointer("/message/id").and_then(|r| r.as_str()))
                .map(str::to_string)
                .unwrap_or_else(|| {
                    anon_counter += 1;
                    format!("anon-{anon_counter}")
                });

            by_request
                .entry(req_key)
                .and_modify(|(prev_ts, prev_tok)| {
                    *prev_ts = (*prev_ts).max(ts);
                    *prev_tok = (*prev_tok).max(direct_tokens);
                })
                .or_insert((ts, direct_tokens));
        }
    }

    let mut tok_5h: u64 = 0;
    let mut tok_7d: u64 = 0;
    let mut msg_5h: u32 = 0;
    let mut msg_7d: u32 = 0;
    for (ts, tokens) in by_request.values() {
        tok_7d = tok_7d.saturating_add(*tokens);
        msg_7d = msg_7d.saturating_add(1);
        if *ts >= cutoff_5h {
            tok_5h = tok_5h.saturating_add(*tokens);
            msg_5h = msg_5h.saturating_add(1);
        }
    }

    let est_pct_5h = ((tok_5h as f64 / 500_000.0).clamp(0.0, 1.0) * 100.0).round() as u8;
    let est_pct_7d = ((tok_7d as f64 / 5_000_000.0).clamp(0.0, 1.0) * 100.0).round() as u8;

    AccountUsageSnapshot {
        provider: BuiltInAgent::ClaudeCode,
        account_id: account_id.to_string(),
        status: UsageStatus::LocalActivityOnly,
        windows: vec![
            UsageWindow {
                id: "5h".into(),
                label: "5h".into(),
                used_percent: Some(est_pct_5h),
                resets_at_secs: None,
                reset_short: None,
                local_tokens: Some(tok_5h),
                local_messages: Some(msg_5h),
            },
            UsageWindow {
                id: "weekly".into(),
                label: "wk".into(),
                used_percent: Some(est_pct_7d),
                resets_at_secs: None,
                reset_short: None,
                local_tokens: Some(tok_7d),
                local_messages: Some(msg_7d),
            },
        ],
        fetched_at_secs: now_secs,
    }
}

/// Cached official Claude Code `rate_limits` payload captured from `statusLine` JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeRateLimitCache {
    pub five_hour_used_percent: Option<u8>,
    pub five_hour_resets_at: Option<i64>,
    pub seven_day_used_percent: Option<u8>,
    pub seven_day_resets_at: Option<i64>,
    pub updated_at_secs: i64,
}

/// Path to Manta's local cached rate-limit file for a Claude account:
/// `<data_dir>/usage_cache/claude/<sanitized_account_id>.json`.
pub fn claude_usage_cache_path(data_dir: &Path, account_id: &str) -> PathBuf {
    let safe: String = account_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = if safe.is_empty() { "system" } else { &safe };
    data_dir
        .join("usage_cache")
        .join("claude")
        .join(format!("{name}.json"))
}

/// Parses Claude Code's documented `statusLine` JSON stdin payload for `rate_limits`.
pub fn parse_claude_statusline_payload(raw: &str, now_secs: i64) -> Option<ClaudeRateLimitCache> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let rl = v.get("rate_limits").and_then(|r| r.as_object())?;
    let parse_bucket = |key: &str| -> (Option<u8>, Option<i64>) {
        let Some(obj) = rl.get(key).and_then(|b| b.as_object()) else {
            return (None, None);
        };
        let pct = obj
            .get("used_percentage")
            .or_else(|| obj.get("usedPercent"))
            .and_then(|n| n.as_f64())
            .map(|p| p.clamp(0.0, 100.0).round() as u8);
        let reset = obj
            .get("resets_at")
            .or_else(|| obj.get("resetsAt"))
            .and_then(|r| {
                r.as_i64()
                    .or_else(|| r.as_str().and_then(parse_rfc3339_utc_secs))
            })
            .filter(|&ts| ts > 0);
        (pct, reset)
    };
    let (h5_pct, h5_reset) = parse_bucket("five_hour");
    let (d7_pct, d7_reset) = parse_bucket("seven_day");
    if h5_pct.is_none() && d7_pct.is_none() {
        return None;
    }
    Some(ClaudeRateLimitCache {
        five_hour_used_percent: h5_pct,
        five_hour_resets_at: h5_reset,
        seven_day_used_percent: d7_pct,
        seven_day_resets_at: d7_reset,
        updated_at_secs: now_secs,
    })
}

/// Atomically writes a [`ClaudeRateLimitCache`] JSON file.
pub fn write_claude_rate_limit_cache(path: &Path, cache: &ClaudeRateLimitCache) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_vec_pretty(cache).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)
}

/// Reads a cached [`ClaudeRateLimitCache`] and converts it to a ready snapshot if present.
pub fn read_claude_rate_limit_cache(
    cache_path: &Path,
    account_id: &str,
    now_secs: i64,
) -> Option<AccountUsageSnapshot> {
    let raw = std::fs::read_to_string(cache_path).ok()?;
    let cache: ClaudeRateLimitCache = serde_json::from_str(&raw).ok()?;
    let mut windows = Vec::new();
    if let Some(pct) = cache.five_hour_used_percent {
        let expired = cache.five_hour_resets_at.is_some_and(|ts| ts <= now_secs);
        let used = if expired { 0 } else { pct.min(100) };
        let resets_at = (!expired).then_some(cache.five_hour_resets_at).flatten();
        windows.push(UsageWindow {
            id: "5h".into(),
            label: "5h".into(),
            used_percent: Some(used),
            resets_at_secs: resets_at,
            reset_short: resets_at.map(|ts| format_relative_reset(ts, now_secs)),
            local_tokens: None,
            local_messages: None,
        });
    }
    if let Some(pct) = cache.seven_day_used_percent {
        let expired = cache.seven_day_resets_at.is_some_and(|ts| ts <= now_secs);
        let used = if expired { 0 } else { pct.min(100) };
        let resets_at = (!expired).then_some(cache.seven_day_resets_at).flatten();
        windows.push(UsageWindow {
            id: "weekly".into(),
            label: "wk".into(),
            used_percent: Some(used),
            resets_at_secs: resets_at,
            reset_short: resets_at.map(|ts| format_relative_reset(ts, now_secs)),
            local_tokens: None,
            local_messages: None,
        });
    }
    if windows.is_empty() {
        return None;
    }
    Some(AccountUsageSnapshot {
        provider: BuiltInAgent::ClaudeCode,
        account_id: account_id.to_string(),
        status: UsageStatus::Ready,
        windows,
        fetched_at_secs: cache.updated_at_secs,
    })
}

/// Top-level telemetry collector for any `(provider, account_id)`.
pub fn collect_account_usage(
    provider: BuiltInAgent,
    account_id: &str,
    account_dir: Option<&Path>,
    binary_path: Option<&Path>,
    isolation_env: &[(String, String)],
    data_dir: Option<&Path>,
    now_secs: i64,
) -> AccountUsageSnapshot {
    match provider {
        BuiltInAgent::Antigravity => match binary_path {
            Some(bin) => collect_agy_usage(bin, account_id, isolation_env, now_secs),
            None => AccountUsageSnapshot {
                provider,
                account_id: account_id.to_string(),
                status: UsageStatus::Unavailable("agy CLI not detected".into()),
                windows: Vec::new(),
                fetched_at_secs: now_secs,
            },
        },
        BuiltInAgent::Codex => {
            if let Some(dir) = account_dir {
                let snap = collect_codex_usage_from_dir(dir, account_id, now_secs);
                if snap.status == UsageStatus::Ready {
                    return snap;
                }
                if let Some(orca) = try_collect_orca_rate_limits(provider, account_id, now_secs) {
                    return orca;
                }
                return snap;
            }
            if let Some(orca) = try_collect_orca_rate_limits(provider, account_id, now_secs) {
                return orca;
            }
            AccountUsageSnapshot {
                provider,
                account_id: account_id.to_string(),
                status: UsageStatus::NotSignedIn,
                windows: Vec::new(),
                fetched_at_secs: now_secs,
            }
        }
        BuiltInAgent::ClaudeCode => {
            if let Some(dd) = data_dir {
                let cache_path = claude_usage_cache_path(dd, account_id);
                if let Some(snap) = read_claude_rate_limit_cache(&cache_path, account_id, now_secs)
                {
                    return snap;
                }
            }
            if let Some(orca) = try_collect_orca_rate_limits(provider, account_id, now_secs) {
                return orca;
            }
            match account_dir {
                Some(dir) => collect_claude_usage_from_dir(dir, account_id, now_secs),
                None => AccountUsageSnapshot {
                    provider,
                    account_id: account_id.to_string(),
                    status: UsageStatus::NotSignedIn,
                    windows: Vec::new(),
                    fetched_at_secs: now_secs,
                },
            }
        }
        _ => AccountUsageSnapshot {
            provider,
            account_id: account_id.to_string(),
            status: UsageStatus::Unavailable("No local usage feed".into()),
            windows: Vec::new(),
            fetched_at_secs: now_secs,
        },
    }
}

fn collect_recent_jsonl_files(root: &Path, limit: usize) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                let mtime = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                found.push((mtime, path));
            }
        }
    }
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.truncate(limit);
    found.into_iter().map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_parser_and_relative_reset_format() {
        let ts = parse_rfc3339_utc_secs("2026-12-08T05:47:00Z").unwrap();
        let now = parse_rfc3339_utc_secs("2026-12-08T02:00:00Z").unwrap();
        assert_eq!(ts - now, 3 * 3600 + 47 * 60);
        assert_eq!(format_relative_reset(ts, now), "3h 47m");
        assert_eq!(format_relative_reset(now + 3 * 86_400 + 2 * 3600, now), "3d 2h");
        assert_eq!(format_relative_reset(now - 5, now), "now");

        // Offset support
        let with_offset = parse_rfc3339_utc_secs("2026-12-08T12:47:00+07:00").unwrap();
        assert_eq!(with_offset, ts);
        assert!(parse_rfc3339_utc_secs("not-a-timestamp").is_none());
    }

    #[test]
    fn parses_agy_usage_json_buckets_and_ignores_epoch_zero_reset() {
        let now = parse_rfc3339_utc_secs("2026-12-07T19:23:00Z").unwrap();
        let fixture = r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gemini-weekly", "remaining_fraction": 0.5418, "reset_time": "2026-12-14T06:50:41Z"},
                                {"id": "gemini-5h", "remaining_fraction": 0.2311, "reset_time": "2026-12-07T21:50:41Z"}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {"id": "3p-weekly", "remaining_fraction": 0.5, "reset_time": "2026-12-10T15:48:20Z"},
                                {"id": "3p-5h", "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"}
                            ]
                        }
                    ]
                }
            }
        }"#;

        let snap = parse_agy_usage_json(fixture, "system", now);
        assert_eq!(snap.status, UsageStatus::Ready);
        assert_eq!(snap.windows.len(), 4);
        // 5h ordered before weekly in each group.
        assert_eq!(snap.windows[0].label, "Gemini 5h");
        assert_eq!(snap.windows[0].used_percent, Some(77));
        assert_eq!(snap.windows[0].reset_short.as_deref(), Some("2h 27m"));
        assert_eq!(snap.windows[1].label, "Gemini wk");
        assert_eq!(snap.windows[1].used_percent, Some(46));
        assert_eq!(snap.windows[2].label, "Claude/GPT 5h");
        assert_eq!(snap.windows[2].used_percent, Some(0));
        assert_eq!(snap.windows[2].resets_at_secs, None);
        assert_eq!(snap.windows[2].reset_short, None);
        assert_eq!(snap.windows[3].label, "Claude/GPT wk");
        assert_eq!(snap.windows[3].used_percent, Some(50));

        // Corrupt JSON does not panic.
        let bad = parse_agy_usage_json("{corrupt", "system", now);
        assert!(matches!(bad.status, UsageStatus::Unavailable(_)));
    }

    #[test]
    fn collects_codex_rate_limits_from_session_jsonl() {
        let tmp = tempfile::tempdir().unwrap();
        let sdir = tmp.path().join("sessions").join("2026").join("12").join("08");
        std::fs::create_dir_all(&sdir).unwrap();
        let now = parse_rfc3339_utc_secs("2026-12-08T01:00:00Z").unwrap();
        let jsonl = format!(
            "{}\n{}\n{}\n",
            "corrupt-line-ignored",
            r#"{"timestamp":"2026-12-08T00:30:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":12.4,"resets_at":1796698800},"secondary":{"used_percent":28.0,"resets_at":"2026-12-11T03:00:00Z"}}}}"#,
            r#"{"timestamp":"2026-12-08T00:45:00Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":18.6,"resets_at":"2026-12-08T05:12:00Z"},"secondary":{"used_percent":35.0,"resets_at":"2026-12-11T03:00:00Z"}}}}"#,
        );
        std::fs::write(sdir.join("rollout-1.jsonl"), jsonl).unwrap();

        let snap = collect_codex_usage_from_dir(tmp.path(), "system", now);
        assert_eq!(snap.status, UsageStatus::Ready);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].label, "5h");
        assert_eq!(snap.windows[0].used_percent, Some(19));
        assert_eq!(snap.windows[0].reset_short.as_deref(), Some("4h 12m"));
        assert_eq!(snap.windows[1].label, "wk");
        assert_eq!(snap.windows[1].used_percent, Some(35));
    }

    #[test]
    fn aggregates_claude_5h_and_7d_deduplicating_streaming_chunks_and_ignoring_corrupt_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let pdir = tmp.path().join("projects").join("manta");
        std::fs::create_dir_all(&pdir).unwrap();
        let now = parse_rfc3339_utc_secs("2026-12-08T10:00:00Z").unwrap();
        let jsonl = concat!(
            "{broken json\n",
            // Two streaming chunks for the same requestId — should count once with max direct tokens
            // and exclude cache_read_input_tokens.
            r#"{"requestId":"req-1","timestamp":"2026-12-08T08:00:00Z","message":{"usage":{"input_tokens":1000,"output_tokens":100,"cache_read_input_tokens":50000}}}"#, "\n",
            r#"{"requestId":"req-1","timestamp":"2026-12-08T08:00:02Z","message":{"usage":{"input_tokens":1000,"output_tokens":500,"cache_read_input_tokens":50000}}}"#, "\n",
            r#"{"requestId":"req-2","timestamp":"2026-12-06T08:00:00Z","message":{"usage":{"input_tokens":5000,"output_tokens":1000,"cache_creation_input_tokens":400}}}"#, "\n",
            r#"{"requestId":"req-old","timestamp":"2026-11-20T08:00:00Z","message":{"usage":{"input_tokens":99999}}}"#, "\n",
        );
        std::fs::write(pdir.join("sess.jsonl"), jsonl).unwrap();

        let snap = collect_claude_usage_from_dir(tmp.path(), "work", now);
        assert_eq!(snap.status, UsageStatus::LocalActivityOnly);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].local_tokens, Some(1500));
        assert_eq!(snap.windows[0].local_messages, Some(1));
        assert_eq!(snap.windows[1].local_tokens, Some(7900));
        assert_eq!(snap.windows[1].local_messages, Some(2));
    }

    #[test]
    fn parses_and_caches_claude_statusline_rate_limits_with_expiry_rollover() {
        let tmp = tempfile::tempdir().unwrap();
        let now = parse_rfc3339_utc_secs("2026-12-08T00:00:00Z").unwrap();
        let raw = format!(
            r#"{{"model":{{"display_name":"Claude Opus"}},"rate_limits":{{"five_hour":{{"used_percentage":14,"resets_at":{}}},"seven_day":{{"used_percentage":60,"resets_at":{}}}}}}}"#,
            now + 7200,
            now + 3 * 86_400
        );
        let parsed = parse_claude_statusline_payload(&raw, now).unwrap();
        assert_eq!(parsed.five_hour_used_percent, Some(14));
        assert_eq!(parsed.seven_day_used_percent, Some(60));

        let path = claude_usage_cache_path(tmp.path(), "clearer");
        write_claude_rate_limit_cache(&path, &parsed).unwrap();

        let snap = collect_account_usage(
            BuiltInAgent::ClaudeCode,
            "clearer",
            None,
            None,
            &[],
            Some(tmp.path()),
            now,
        );
        assert_eq!(snap.status, UsageStatus::Ready);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].label, "5h");
        assert_eq!(snap.windows[0].used_percent, Some(14));
        assert_eq!(snap.windows[0].reset_short.as_deref(), Some("2h"));
        assert_eq!(snap.windows[1].label, "wk");
        assert_eq!(snap.windows[1].used_percent, Some(60));
        assert_eq!(snap.windows[1].reset_short.as_deref(), Some("3d"));

        // After 5h reset passes, 5h smoothly rolls to 0% while Weekly stays 60%.
        let later = read_claude_rate_limit_cache(&path, "clearer", now + 7205).unwrap();
        assert_eq!(later.windows[0].used_percent, Some(0));
        assert_eq!(later.windows[0].reset_short, None);
        assert_eq!(later.windows[1].used_percent, Some(60));
    }

    #[test]
    fn parses_orca_rate_limits_json_for_claude_session_and_weekly() {
        let now = 1_796_674_400i64;
        let fixture = r#"{
            "ok": true,
            "result": {
                "rateLimits": {
                    "claude": {
                        "provider": "claude",
                        "status": "ok",
                        "updatedAt": 1796674389899,
                        "session": { "usedPercent": 0, "windowMinutes": 300, "resetsAt": null },
                        "weekly": { "usedPercent": 60, "windowMinutes": 10080, "resetsAt": 1796936399626 }
                    }
                }
            }
        }"#;
        let snap =
            parse_orca_rate_limits_json(fixture, BuiltInAgent::ClaudeCode, "system", now).unwrap();
        assert_eq!(snap.status, UsageStatus::Ready);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].label, "5h");
        assert_eq!(snap.windows[0].used_percent, Some(0));
        assert_eq!(snap.windows[1].label, "wk");
        assert_eq!(snap.windows[1].used_percent, Some(60));
        assert_eq!(snap.windows[1].reset_short.as_deref(), Some("3d"));
    }
}
