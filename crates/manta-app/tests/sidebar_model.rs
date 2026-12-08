use manta_app::sidebar::{AgentGroup, AgentRow, elapsed_label, group_agents};
use manta_core::connection::WorktreeKey;

fn row(id: &str, exited: bool, pending: usize, started: u64) -> AgentRow {
    AgentRow {
        session_id: id.into(),
        worktree: WorktreeKey::new("c", "db"),
        title: "t".into(),
        connection_name: "conn".into(),
        exited,
        pending,
        started_at_ms: started,
    }
}

fn ids(rows: &[AgentRow]) -> Vec<&str> {
    rows.iter().map(|r| r.session_id.as_str()).collect()
}

#[test]
fn groups_in_fixed_order_and_omits_empty() {
    let g = group_agents(vec![row("e", true, 0, 1), row("a", false, 2, 1)]);
    let kinds: Vec<_> = g.iter().map(|(k, _)| *k).collect();
    assert_eq!(kinds, vec![AgentGroup::NeedsApproval, AgentGroup::Exited]);
    assert_eq!(AgentGroup::NeedsApproval.label(), "Needs approval");
    assert_eq!(AgentGroup::Running.label(), "Running");
    assert_eq!(AgentGroup::Exited.label(), "Exited");
}

#[test]
fn pending_wins_over_exited() {
    let g = group_agents(vec![row("x", true, 1, 1)]);
    assert_eq!(g[0].0, AgentGroup::NeedsApproval);
}

#[test]
fn newest_first_within_a_group() {
    let g = group_agents(vec![
        row("old", false, 0, 1),
        row("b", false, 0, 5),
        row("a", false, 0, 5),
    ]);
    assert_eq!(g[0].0, AgentGroup::Running);
    assert_eq!(ids(&g[0].1), vec!["a", "b", "old"]);
}

#[test]
fn elapsed_label_boundaries() {
    for (d, want) in [
        (0, "<1m"),
        (59_999, "<1m"),
        (60_000, "1m"),
        (3_599_999, "59m"),
        (3_600_000, "1h"),
        (172_799_999, "47h"),
        (172_800_000, "2d"),
    ] {
        assert_eq!(elapsed_label(d, 0), want, "d={d}");
    }
}

#[test]
fn elapsed_label_saturates_on_clock_skew() {
    assert_eq!(elapsed_label(10, 20), "<1m");
}

#[test]
fn connection_label_falls_back_to_id() {
    use manta_app::sidebar::connection_label;
    assert_eq!(connection_label(Some("Prod DB"), "c1"), "Prod DB");
    assert_eq!(connection_label(None, "c1"), "c1");
}
