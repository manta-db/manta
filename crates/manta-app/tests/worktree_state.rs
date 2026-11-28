use manta_app::state::{SplitAxis, SplitNode, TabId, TabKind, WorkspaceState, WorktreeState};
use manta_app::ui::prefs::UiPrefs;
use manta_core::connection::WorktreeKey;

fn agent(id: &str) -> TabKind {
    TabKind::Agent {
        agent_session_id: id.into(),
    }
}

fn table(object: &str) -> TabKind {
    TabKind::Table {
        object: object.into(),
        jump: None,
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
        saved: None,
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
                    draft: "SELECT * FROM orders".into(),
                    saved: None,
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
        saved: None,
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

#[test]
fn activate_tab_reaches_hidden_tabs_and_keeps_visible_layout() {
    let mut wt = WorktreeState::default();
    let orders = wt.open_tab(table("orders"));
    let users = wt.open_tab(table("users"));
    // `orders` is hidden behind `users` in the single pane.
    assert_eq!(wt.split_root, SplitNode::Leaf(users));

    assert!(wt.activate_tab(orders));
    assert_eq!(wt.split_root, SplitNode::Leaf(orders));
    assert_eq!(wt.active_tab, Some(orders));
    assert_eq!(wt.tabs.len(), 2, "activating never closes a tab");

    // A visible tab just becomes active; the layout is unchanged.
    let agent_tab = wt.split(orders, SplitAxis::Horizontal, agent("agent-1"));
    let layout = wt.split_root.clone();
    assert!(wt.activate_tab(orders));
    assert_eq!(wt.active_tab, Some(orders));
    assert_eq!(wt.split_root, layout);

    // A hidden tab replaces the active pane's tab, leaving other panes alone.
    assert!(wt.activate_tab(users));
    assert_eq!(
        wt.split_root,
        SplitNode::Split {
            axis: SplitAxis::Horizontal,
            children: vec![SplitNode::Leaf(users), SplitNode::Leaf(agent_tab)],
        }
    );
    assert_eq!(wt.active_tab, Some(users));

    assert!(!wt.activate_tab(TabId(999)), "unknown tab is a no-op");
    assert_eq!(wt.active_tab, Some(users));
}

#[test]
fn live_agents_are_duplicate_free_and_shared_sessions_survive_closing_one_tab() {
    let mut wt = WorktreeState::default();
    let first = wt.open_tab(agent("agent-1"));
    let second = wt.open_tab(agent("agent-1"));
    let other = wt.open_tab(agent("agent-2"));
    assert_eq!(
        wt.live_agents,
        vec!["agent-1".to_string(), "agent-2".to_string()]
    );

    // Another tab still uses agent-1: nothing to revoke yet.
    assert_eq!(wt.close_tab(first), None);
    assert_eq!(
        wt.live_agents,
        vec!["agent-1".to_string(), "agent-2".to_string()]
    );
    assert_eq!(wt.close_tab(second), Some("agent-1".to_string()));
    assert_eq!(wt.live_agents, vec!["agent-2".to_string()]);
    assert_eq!(wt.close_tab(other), Some("agent-2".to_string()));
    assert!(wt.live_agents.is_empty());
}

#[test]
fn worktree_lookup_does_not_create_state() {
    let mut ws = WorkspaceState::default();
    let key = WorktreeKey::new("conn-1", "db_a");
    assert!(ws.worktree(&key).is_none());
    ws.worktree_mut(&key).open_tab(agent("agent-1"));
    assert_eq!(
        ws.worktree(&key).map(|wt| wt.live_agents.clone()),
        Some(vec!["agent-1".to_string()])
    );
}

/// Review Focus #4: collapsing and reopening the side columns changes only the UI prefs;
/// selection, tabs, drafts and live agents of every worktree stay as they were.
#[test]
fn collapse_keeps_workspace_state() {
    let db_a = WorktreeKey::new("conn-1", "db_a");
    let db_b = WorktreeKey::new("conn-1", "db_b");
    let mut ws = WorkspaceState::default();
    ws.select_worktree(db_b.clone());
    ws.worktree_mut(&db_b).open_tab(table("sessions"));
    ws.select_worktree(db_a.clone());
    let wt = ws.worktree_mut(&db_a);
    wt.open_tab(table("orders"));
    let query = wt.open_tab(TabKind::Query {
        draft: String::new(),
        saved: None,
    });
    wt.set_draft(query, "SELECT 1".into());
    wt.split(query, SplitAxis::Horizontal, agent("agent-1"));
    let snapshot = |ws: &WorkspaceState| {
        (
            ws.selected_connection().map(str::to_string),
            ws.active_worktree_key().cloned(),
            ws.worktree(&db_a).cloned(),
            ws.worktree(&db_b).cloned(),
        )
    };
    let before = snapshot(&ws);

    let mut prefs = UiPrefs::default();
    prefs.toggle_connections();
    prefs.toggle_worktree();
    assert!(prefs.connections_collapsed && prefs.worktree_collapsed);
    assert_eq!(snapshot(&ws), before);
    prefs.toggle_connections();
    prefs.toggle_worktree();
    assert_eq!(prefs, UiPrefs::default());

    assert_eq!(snapshot(&ws), before);
    let a = ws.worktree(&db_a).expect("db_a");
    assert_eq!(a.live_agents, vec!["agent-1".to_string()]);
    assert!(a.tabs.iter().any(|t| t.kind
        == TabKind::Query {
            draft: "SELECT 1".into(),
            saved: None,
        }));
    assert_eq!(ws.active_worktree_key(), Some(&db_a));
}

/// Deleting a connection forgets its worktrees and, when it was selected, the selection;
/// other connections keep theirs.
#[test]
fn forget_connection_drops_its_worktrees_and_selection() {
    let gone = WorktreeKey::new("conn-1", "db_a");
    let kept = WorktreeKey::new("conn-2", "db_b");
    let mut ws = WorkspaceState::default();
    ws.worktree_mut(&kept).open_tab(table("orders"));
    ws.select_worktree(gone.clone());
    ws.worktree_mut(&gone).open_tab(table("users"));

    ws.forget_connection("conn-1");
    assert!(ws.worktree(&gone).is_none());
    assert_eq!(ws.selected_connection(), None);
    assert_eq!(ws.active_worktree_key(), None);
    assert_eq!(ws.worktree(&kept).map(|wt| wt.tabs.len()), Some(1));

    ws.select_worktree(kept.clone());
    ws.forget_connection("conn-1");
    assert_eq!(ws.selected_connection(), Some("conn-2"));
    assert_eq!(ws.active_worktree_key(), Some(&kept));
}

/// A saved query opens once in a Query tab titled with its name; linking an open tab renames
/// it, and deleting the saved query unlinks its tabs (keeping their text).
#[test]
fn saved_query_tabs_link_and_unlink() {
    let mut wt = WorktreeState::default();
    let tab = wt.open_saved_query("q1", "Active users", "SELECT 1");
    assert_eq!(wt.tabs[0].title, "Active users");
    assert_eq!(wt.query_link(tab), Some("q1"));
    wt.open_tab(table("orders"));
    // Already open: shown again, not duplicated.
    assert_eq!(wt.open_saved_query("q1", "Active users", "ignored"), tab);
    assert_eq!(wt.active_tab, Some(tab));
    assert_eq!(wt.tabs.len(), 2);

    let scratch = wt.open_tab(TabKind::Query {
        draft: "SELECT 2".into(),
        saved: None,
    });
    assert_eq!(wt.query_link(scratch), None);
    wt.link_query(scratch, "q2", "Totals");
    assert_eq!(wt.query_link(scratch), Some("q2"));
    assert_eq!(wt.tabs[2].title, "Totals");

    wt.unlink_saved("q1");
    assert_eq!(wt.query_link(tab), None);
    assert_eq!(wt.tabs[0].title, "Query");
    assert_eq!(
        wt.tabs[0].kind,
        TabKind::Query {
            draft: "SELECT 1".into(),
            saved: None,
        }
    );
    assert_eq!(wt.query_link(scratch), Some("q2"));
}
