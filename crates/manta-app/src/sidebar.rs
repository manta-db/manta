//! Left-sidebar agent list model: groups agents across connections by attention needed.

use manta_core::connection::WorktreeKey;

use crate::agent_status::AgentState;

/// Agents list groups are the agent states, in this order, labelled by [`AgentState::label`].
pub type AgentGroup = AgentState;

const GROUP_ORDER: [AgentGroup; 5] = [
    AgentState::NeedsYou,
    AgentState::Done,
    AgentState::Working,
    AgentState::Idle,
    AgentState::Exited,
];

#[derive(Clone, Debug, PartialEq)]
pub struct AgentRow {
    pub session_id: String,
    pub worktree: WorktreeKey,
    pub title: String,
    pub connection_name: String,
    pub state: AgentState,
    /// When `state` last changed (ms since epoch), for ordering and the age label.
    pub changed_at_ms: u64,
    /// Pending Manta approvals, for the count badge.
    pub pending: usize,
    /// Its tab is out of the tab row.
    pub settled: bool,
}

/// The connection name, or its id while the connection list is not loaded or the connection is gone,
/// so an agent row (and any pending approval on it) is never dropped.
pub fn connection_label(name: Option<&str>, id: &str) -> String {
    name.unwrap_or(id).to_string()
}

/// Buckets rows by state (Needs you, Done, Working, Idle, Exited), most recent change first,
/// empty groups omitted.
pub fn group_agents(rows: Vec<AgentRow>) -> Vec<(AgentGroup, Vec<AgentRow>)> {
    let mut out: Vec<(AgentGroup, Vec<AgentRow>)> = GROUP_ORDER.map(|g| (g, Vec::new())).into();
    for r in rows {
        let i = GROUP_ORDER
            .iter()
            .position(|g| *g == r.state)
            .unwrap_or_default();
        out[i].1.push(r);
    }
    out.retain_mut(|(_, rows)| {
        rows.sort_by(|a, b| {
            b.changed_at_ms
                .cmp(&a.changed_at_ms)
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

/// Spec Call 7: a sidebar agent row click peeks (rather than going to the agent) when the agent
/// is in the shown worktree with its pane not drawn, and it was a Ctrl/Cmd-click or its tab is
/// settled.
pub fn should_peek(secondary: bool, settled: bool, pane_drawn: bool, same_worktree: bool) -> bool {
    same_worktree && !pane_drawn && (secondary || settled)
}

#[cfg(test)]
mod peek_tests {
    use super::should_peek;

    #[test]
    fn peek_rules() {
        assert!(should_peek(true, false, false, true));
        assert!(should_peek(false, true, false, true));
        assert!(
            !should_peek(false, false, false, true),
            "plain click goes there"
        );
        assert!(
            !should_peek(true, true, true, true),
            "drawn pane is never peeked"
        );
        assert!(
            !should_peek(true, true, false, false),
            "other worktree switches"
        );
    }
}
