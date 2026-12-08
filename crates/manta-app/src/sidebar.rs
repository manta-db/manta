//! Left-sidebar agent list model: groups agents across connections by attention needed.

use manta_core::connection::WorktreeKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentGroup {
    NeedsApproval,
    Running,
    Exited,
}

impl AgentGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsApproval => "Needs approval",
            Self::Running => "Running",
            Self::Exited => "Exited",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentRow {
    pub session_id: String,
    pub worktree: WorktreeKey,
    pub title: String,
    pub connection_name: String,
    pub exited: bool,
    pub pending: usize,
    pub started_at_ms: u64,
}

/// The connection name, or its id while the connection list is not loaded or the connection is gone,
/// so an agent row (and any pending approval on it) is never dropped.
pub fn connection_label(name: Option<&str>, id: &str) -> String {
    name.unwrap_or(id).to_string()
}

/// Buckets rows (pending approval, else exited, else running), newest first, empty groups omitted.
pub fn group_agents(rows: Vec<AgentRow>) -> Vec<(AgentGroup, Vec<AgentRow>)> {
    let mut out: Vec<(AgentGroup, Vec<AgentRow>)> = [
        AgentGroup::NeedsApproval,
        AgentGroup::Running,
        AgentGroup::Exited,
    ]
    .map(|g| (g, Vec::new()))
    .into();
    for r in rows {
        let i = if r.pending > 0 {
            0
        } else if r.exited {
            2
        } else {
            1
        };
        out[i].1.push(r);
    }
    out.retain_mut(|(_, rows)| {
        rows.sort_by(|a, b| {
            b.started_at_ms
                .cmp(&a.started_at_ms)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        !rows.is_empty()
    });
    out
}

/// Compact age: `<1m`, `{m}m`, `{h}h` (under 48h), then `{d}d`.
pub fn elapsed_label(now_ms: u64, started_at_ms: u64) -> String {
    let m = now_ms.saturating_sub(started_at_ms) / 60_000;
    match m {
        0 => "<1m".into(),
        1..60 => format!("{m}m"),
        60..2880 => format!("{}h", m / 60),
        _ => format!("{}d", m / 1440),
    }
}
