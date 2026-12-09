use manta_app::agent_status::AgentState;
use manta_app::sidebar::{AgentGroup, AgentRow, elapsed_label, group_agents};
use manta_core::connection::WorktreeKey;

fn row(id: &str, state: AgentState, pending: usize, changed: u64) -> AgentRow {
    AgentRow {
        settled: false,
        session_id: id.into(),
        worktree: WorktreeKey::new("c", "db"),
        title: "t".into(),
        connection_name: "conn".into(),
        state,
        changed_at_ms: changed,
        pending,
    }
}

fn ids(rows: &[AgentRow]) -> Vec<&str> {
    rows.iter().map(|r| r.session_id.as_str()).collect()
}

#[test]
fn groups_in_fixed_order_and_omits_empty() {
    let g = group_agents(vec![
        row("e", AgentState::Exited, 0, 1),
        row("a", AgentState::NeedsYou, 2, 1),
    ]);
    let kinds: Vec<_> = g.iter().map(|(k, _)| *k).collect();
    assert_eq!(kinds, vec![AgentGroup::NeedsYou, AgentGroup::Exited]);
}

#[test]
fn groups_follow_status_order() {
    let g = group_agents(vec![
        row("x", AgentState::Exited, 0, 1),
        row("i", AgentState::Idle, 0, 1),
        row("w", AgentState::Working, 0, 1),
        row("d", AgentState::Done, 0, 1),
        row("n", AgentState::NeedsYou, 1, 1),
    ]);
    let kinds: Vec<_> = g.iter().map(|(k, _)| *k).collect();
    assert_eq!(
        kinds,
        vec![
            AgentGroup::NeedsYou,
            AgentGroup::Done,
            AgentGroup::Working,
            AgentGroup::Idle,
            AgentGroup::Exited,
        ]
    );
    let labels: Vec<_> = kinds.iter().map(|k| k.label()).collect();
    assert_eq!(
        labels,
        vec!["Needs you", "Done", "Working", "Idle", "Exited"]
    );
    for (kind, rows) in &g {
        assert!(rows.iter().all(|r| r.state == *kind));
    }
}

#[test]
fn newest_change_first_within_group() {
    let g = group_agents(vec![
        row("old", AgentState::Working, 0, 1),
        row("b", AgentState::Working, 0, 5),
        row("a", AgentState::Working, 0, 5),
        row("new", AgentState::Working, 0, 9),
    ]);
    assert_eq!(g[0].0, AgentGroup::Working);
    assert_eq!(ids(&g[0].1), vec!["new", "a", "b", "old"]);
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
