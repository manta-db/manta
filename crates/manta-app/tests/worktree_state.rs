use manta_app::state::{SplitAxis, SplitNode, TabKind, WorkspaceState, WorktreeState};
use manta_core::connection::WorktreeKey;

fn agent(id: &str) -> TabKind {
    TabKind::Agent {
        agent_session_id: id.into(),
    }
}

fn table(object: &str) -> TabKind {
    TabKind::Table {
        object: object.into(),
    }
}

/// Review Focus #5: each database keeps its own tabs, drafts, splits and live agents.
#[test]
fn switching_databases_preserves_everything() {
    let db_a = WorktreeKey::new("conn-1", "db_a");
    let db_b = WorktreeKey::new("conn-1", "db_b");
    let mut ws = WorkspaceState::default();
    ws.select_connection("conn-1");
    ws.select_worktree(db_a.clone());

    let wt = ws.worktree_mut(&db_a);
    let orders = wt.open_tab(table("orders"));
    let query = wt.open_tab(TabKind::Query {
        draft: String::new(),
    });
    wt.set_draft(query, "SELECT * FROM orders".into());
    let agent_tab = wt.split(query, SplitAxis::Vertical, agent("agent-1"));
    let snapshot = ws.active_worktree().expect("db_a active").clone();

    ws.select_worktree(db_b.clone());
    let sessions = ws.worktree_mut(&db_b).open_tab(table("sessions"));
    let b = ws.active_worktree().expect("db_b active");
    assert_eq!(b.tabs.len(), 1);
    assert_eq!(b.tabs[0].title, "sessions");
    assert_eq!(b.split_root, SplitNode::Leaf(sessions));
    assert!(b.live_agents.is_empty());

    ws.select_worktree(db_a.clone());
    assert_eq!(ws.active_worktree_key(), Some(&db_a));
    let a = ws.active_worktree().expect("db_a active again");
    assert_eq!(a, &snapshot);
    let kinds: Vec<_> = a.tabs.iter().map(|t| (t.id, t.kind.clone())).collect();
    assert_eq!(
        kinds,
        vec![
            (orders, table("orders")),
            (
                query,
                TabKind::Query {
                    draft: "SELECT * FROM orders".into()
                }
            ),
            (agent_tab, agent("agent-1")),
        ]
    );
    assert_eq!(
        a.split_root,
        SplitNode::Split {
            axis: SplitAxis::Vertical,
            children: vec![SplitNode::Leaf(query), SplitNode::Leaf(agent_tab)],
        }
    );
    assert_eq!(a.live_agents, vec!["agent-1".to_string()]);
    assert_eq!(a.active_tab, Some(agent_tab));
}

#[test]
fn closing_agent_tab_reports_session_for_revocation() {
    let mut wt = WorktreeState::default();
    let query = wt.open_tab(TabKind::Query {
        draft: String::new(),
    });
    let agent_tab = wt.split(query, SplitAxis::Horizontal, agent("agent-1"));
    assert_eq!(wt.live_agents, vec!["agent-1".to_string()]);

    assert_eq!(wt.close_tab(agent_tab), Some("agent-1".to_string()));
    assert!(wt.live_agents.is_empty());
    // The single-child split collapses back to the remaining leaf, which becomes active.
    assert_eq!(wt.split_root, SplitNode::Leaf(query));
    assert_eq!(wt.active_tab, Some(query));

    assert_eq!(wt.close_tab(query), None);
    assert!(wt.tabs.is_empty());
    assert_eq!(wt.active_tab, None);
    assert!(wt.split_root.leaves().is_empty());
    assert_eq!(
        wt.close_tab(query),
        None,
        "closing an unknown tab is a no-op"
    );
}

#[test]
fn split_along_same_axis_appends_sibling_and_other_axis_nests() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.split(a, SplitAxis::Horizontal, table("b"));
    // Same axis as the parent split: the new leaf goes right after the target, no nesting.
    let c = wt.split(a, SplitAxis::Horizontal, table("c"));
    assert_eq!(
        wt.split_root,
        SplitNode::Split {
            axis: SplitAxis::Horizontal,
            children: vec![SplitNode::Leaf(a), SplitNode::Leaf(c), SplitNode::Leaf(b)],
        }
    );
    // Different axis: the target leaf is replaced by a nested split [target, new].
    let d = wt.split(c, SplitAxis::Vertical, table("d"));
    assert_eq!(
        wt.split_root,
        SplitNode::Split {
            axis: SplitAxis::Horizontal,
            children: vec![
                SplitNode::Leaf(a),
                SplitNode::Split {
                    axis: SplitAxis::Vertical,
                    children: vec![SplitNode::Leaf(c), SplitNode::Leaf(d)],
                },
                SplitNode::Leaf(b),
            ],
        }
    );
    assert_eq!(wt.active_tab, Some(d));

    // Closing `c` collapses the nested single-child split into a plain leaf.
    assert_eq!(wt.close_tab(c), None);
    assert_eq!(
        wt.split_root,
        SplitNode::Split {
            axis: SplitAxis::Horizontal,
            children: vec![SplitNode::Leaf(a), SplitNode::Leaf(d), SplitNode::Leaf(b)],
        }
    );
    assert_eq!(wt.active_tab, Some(d));
}

#[test]
fn open_tab_shows_new_tab_in_active_pane_and_close_reveals_a_remaining_tab() {
    let mut wt = WorktreeState::default();
    let orders = wt.open_tab(table("orders"));
    assert_eq!(wt.split_root, SplitNode::Leaf(orders));
    let users = wt.open_tab(table("users"));
    // The active pane now shows `users`; `orders` stays open in the tab strip.
    assert_eq!(wt.split_root, SplitNode::Leaf(users));
    assert_eq!(wt.active_tab, Some(users));
    assert_eq!(wt.tabs.len(), 2);

    wt.close_tab(users);
    assert_eq!(wt.split_root, SplitNode::Leaf(orders));
    assert_eq!(wt.active_tab, Some(orders));
}

#[test]
fn set_draft_only_touches_query_tabs() {
    let mut wt = WorktreeState::default();
    let t = wt.open_tab(table("orders"));
    wt.set_draft(t, "SELECT 1".into());
    assert_eq!(wt.tabs[0].kind, table("orders"));
}
