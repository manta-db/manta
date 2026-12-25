use manta_app::state::{
    DropAnchor, DropTarget, LayoutId, MIN_PANE_RATIO, PaneDrop, RightDockState, RightDockTab,
    SplitAxis, SplitNode, SplitSide, TabId, TabKind, WorkspaceState, WorktreeState,
};
use manta_app::ui::prefs::UiPrefs;
use manta_core::connection::WorktreeKey;
use manta_core::driver::{DataModel, RoutineInfo, RoutineKind};
use manta_core::ipc::UiEvent;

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

fn keyvalue(pattern: &str) -> TabKind {
    TabKind::KeyValue {
        pattern: pattern.into(),
        selected_key: None,
    }
}

/// Every open tab is a pane of exactly one layout; layouts are non-empty and focus one of
/// their panes; split sizes match children and sum to 1; non-root splits have at least two
/// children; a layout is active iff any exists; `active_tab()` is the active layout's focus.
fn assert_layout_valid(wt: &WorktreeState) {
    fn walk(node: &SplitNode, root: bool) {
        if let SplitNode::Split {
            sizes, children, ..
        } = node
        {
            assert_eq!(sizes.len(), children.len(), "one size per child");
            let sum: f32 = sizes.iter().sum();
            assert!((sum - 1.0).abs() < 1e-4, "sizes sum to {sum}");
            assert!(
                root || children.len() >= 2,
                "non-root split with < 2 children"
            );
            children.iter().for_each(|c| walk(c, false));
        }
    }
    let layouts = wt.layouts();
    let mut seen = Vec::new();
    for layout in layouts.tabs() {
        let panes = layouts.panes(layout.id);
        assert!(!panes.is_empty(), "empty layout {:?}", layout.id);
        assert!(
            panes.contains(&layout.focused),
            "layout focuses a foreign pane"
        );
        seen.extend(panes.iter().map(|t| t.0));
        walk(&layout.root, true);
    }
    seen.sort();
    let mut open: Vec<u64> = wt.tabs.iter().map(|t| t.id.0).collect();
    open.sort();
    assert_eq!(seen, open, "every open tab is in exactly one layout");
    assert_eq!(layouts.active().is_some(), !layouts.tabs().is_empty());
    assert_eq!(wt.active_tab(), layouts.focused());
    if wt.active_tab().is_none() {
        assert!(wt.tabs.is_empty(), "tabs open but nothing focused");
    }
}

/// Opens a Table tab per name and splits each to the right of the previous one, so they share
/// the first one's layout (sizes 1/2, 1/4, 1/8 … then the last two equal). Tests only.
fn side_by_side(wt: &mut WorktreeState, names: &[&str]) -> (Vec<TabId>, LayoutId) {
    let tabs: Vec<TabId> = names.iter().map(|n| wt.open_tab(table(n))).collect();
    for pair in tabs.windows(2) {
        assert!(wt.split_tab(pair[1], pair[0], SplitSide::Right));
    }
    let layout = wt.layouts().layout_of(tabs[0]).unwrap();
    (tabs, layout)
}

/// Panes of every layout, in tab-row and layout order.
fn layout_panes(wt: &WorktreeState) -> Vec<Vec<TabId>> {
    let layouts = wt.layouts();
    layouts.tabs().iter().map(|l| layouts.panes(l.id)).collect()
}

fn root(wt: &WorktreeState, layout: LayoutId) -> &SplitNode {
    &wt.layouts().get(layout).unwrap().root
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
        file: None,
    });
    wt.set_draft(query, "SELECT * FROM orders".into());
    let agent_tab = wt.open_tab(agent("agent-1"));
    let snapshot = ws.active_worktree().expect("db_a active").clone();

    ws.select_worktree(db_b.clone());
    let sessions = ws.worktree_mut(&db_b).open_tab(table("sessions"));
    let b = ws.active_worktree().expect("db_b active");
    assert_eq!(b.tabs.len(), 1);
    assert_eq!(b.tabs[0].title, "sessions");
    assert_eq!(b.shown_tabs(), vec![sessions]);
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
                    file: None,
                }
            ),
            (agent_tab, agent("agent-1")),
        ]
    );
    assert_eq!(
        layout_panes(a),
        vec![vec![orders], vec![query], vec![agent_tab]]
    );
    assert_eq!(a.shown_tabs(), vec![agent_tab]);
    assert_layout_valid(a);
    assert_eq!(a.live_agents, vec!["agent-1".to_string()]);
    assert_eq!(a.active_tab(), Some(agent_tab));
}

#[test]
fn closing_agent_tab_reports_session_for_revocation() {
    let mut wt = WorktreeState::default();
    let query = wt.open_tab(TabKind::Query {
        draft: String::new(),
        saved: None,
        file: None,
    });
    let agent_tab = wt.open_tab(agent("agent-1"));
    assert_eq!(wt.live_agents, vec!["agent-1".to_string()]);

    assert_eq!(wt.close_tab(agent_tab), Some("agent-1".to_string()));
    assert!(wt.live_agents.is_empty());
    assert_eq!(wt.shown_tabs(), vec![query]);
    assert_eq!(wt.active_tab(), Some(query));
    assert_layout_valid(&wt);

    assert_eq!(wt.close_tab(query), None);
    assert!(wt.tabs.is_empty());
    assert_eq!(wt.active_tab(), None);
    assert!(wt.layouts().tabs().is_empty());
    assert_eq!(
        wt.close_tab(query),
        None,
        "closing an unknown tab is a no-op"
    );
}

#[test]
fn open_tab_creates_a_new_active_layout() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(agent("s1"));
    let first = wt.layouts().active().unwrap();
    let users = wt.open_object("users".into());
    let second = wt.layouts().active().unwrap();
    assert_ne!(first, second, "every open gets its own layout");
    assert_eq!(layout_panes(&wt), vec![vec![a], vec![users]]);
    assert_eq!(wt.shown_tabs(), vec![users]);
    assert_eq!(wt.active_tab(), Some(users));
    assert_eq!(
        wt.live_agents,
        vec!["s1".to_string()],
        "the agent in an inactive layout stays live"
    );
    assert!(wt.visible_agent_sessions().is_empty());
    assert_layout_valid(&wt);
}

#[test]
fn close_focused_pane_moves_focus_within_its_layout() {
    let mut wt = WorktreeState::default();
    let (tabs, layout) = side_by_side(&mut wt, &["a", "b", "c"]);
    let (a, b, c) = (tabs[0], tabs[1], tabs[2]);
    let other = wt.open_tab(table("other"));
    wt.activate_tab(b);
    wt.close_tab(b);
    assert_eq!(wt.layouts().active(), Some(layout), "stays in its layout");
    assert_eq!(
        wt.active_tab(),
        Some(c),
        "the pane focused before takes focus"
    );
    assert_eq!(wt.shown_tabs(), vec![a, c]);
    wt.close_tab(a);
    assert_eq!(wt.active_tab(), Some(c), "no previous pane: the next one");
    assert_eq!(layout_panes(&wt), vec![vec![c], vec![other]]);
    assert_layout_valid(&wt);
}

#[test]
fn closing_last_pane_of_a_split_gives_its_ratio_to_the_previous_sibling() {
    let mut wt = WorktreeState::default();
    let (tabs, layout) = side_by_side(&mut wt, &["a", "b", "c"]);
    let (a, b, c) = (tabs[0], tabs[1], tabs[2]);
    assert_eq!(
        root(&wt, layout),
        &SplitNode::Split {
            axis: SplitAxis::Horizontal,
            sizes: vec![0.5, 0.25, 0.25],
            children: vec![SplitNode::Leaf(a), SplitNode::Leaf(b), SplitNode::Leaf(c)],
        }
    );
    assert_layout_valid(&wt);

    wt.close_tab(c);
    match root(&wt, layout) {
        SplitNode::Split {
            sizes, children, ..
        } => {
            assert_eq!(sizes, &vec![0.5, 0.5]);
            assert_eq!(children.len(), 2);
        }
        other => panic!("expected a split, got {other:?}"),
    }
    assert_layout_valid(&wt);

    // No previous sibling: the next one takes the share; the root collapses to it.
    wt.close_tab(a);
    assert_eq!(root(&wt, layout), &SplitNode::Leaf(b));
    assert_eq!(wt.active_tab(), Some(b));
    assert_layout_valid(&wt);
}

#[test]
fn focus_moves_to_the_previous_layout_when_the_focused_layout_vanishes() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    wt.activate_tab(c);
    wt.close_tab(c);
    assert_eq!(wt.active_tab(), Some(b));
    wt.activate_tab(a);
    wt.close_tab(a);
    assert_eq!(wt.active_tab(), Some(b), "no previous layout: the next one");
    assert_layout_valid(&wt);
}

/// Review Focus 1: closing a pane elsewhere never steals focus from the focused pane.
#[test]
fn closing_an_unfocused_pane_keeps_focus() {
    let mut wt = WorktreeState::default();
    let (tabs, _) = side_by_side(&mut wt, &["users"]);
    let users = tabs[0];
    let term = wt.open_tab_beside(users, agent("s1"), SplitSide::Right);
    let orders = wt.open_tab(table("orders"));
    wt.activate_tab(term);

    wt.close_tab(orders);
    assert_eq!(wt.active_tab(), Some(term), "a pane of another layout");
    assert_eq!(wt.shown_tabs(), vec![users, term]);
    wt.close_tab(users);
    assert_eq!(wt.active_tab(), Some(term), "a pane of the same layout");
    assert_eq!(wt.shown_tabs(), vec![term]);
    assert_layout_valid(&wt);
}

/// Review Focus 2: closing every tab leaves no layout, not a phantom one.
#[test]
fn closing_every_tab_leaves_no_layout() {
    let mut wt = WorktreeState::default();
    let (tabs, _) = side_by_side(&mut wt, &["a", "b"]);
    let c = wt.open_tab(agent("s1"));
    for tab in [c, tabs[0], tabs[1]] {
        wt.close_tab(tab);
        assert_layout_valid(&wt);
    }
    assert!(wt.layouts().tabs().is_empty());
    assert_eq!(wt.layouts().active(), None);
    assert_eq!(wt.active_tab(), None);
    // A worktree emptied this way opens normally again.
    let d = wt.open_tab(table("d"));
    assert_eq!(wt.shown_tabs(), vec![d]);
    assert_layout_valid(&wt);
}

#[test]
fn open_object_activates_the_existing_pane_in_another_layout() {
    let mut wt = WorktreeState::default();
    let users = wt.open_object("users".into());
    let users_layout = wt.layouts().active().unwrap();
    let term = wt.open_tab(agent("s1"));
    assert_ne!(wt.layouts().active(), Some(users_layout));
    assert_eq!(wt.open_object("users".into()), users);
    assert_eq!(wt.layouts().active(), Some(users_layout));
    assert_eq!(wt.active_tab(), Some(users));
    assert_eq!(
        layout_panes(&wt),
        vec![vec![users], vec![term]],
        "nothing moved"
    );
    assert_eq!(wt.tabs.len(), 2);
    assert_layout_valid(&wt);
}

#[test]
fn set_draft_only_touches_query_tabs() {
    let mut wt = WorktreeState::default();
    let t = wt.open_tab(table("orders"));
    wt.set_draft(t, "SELECT 1".into());
    assert_eq!(wt.tabs[0].kind, table("orders"));
}

#[test]
fn activate_tab_focuses_the_pane_and_its_layout_without_moving_it() {
    let mut wt = WorktreeState::default();
    let orders = wt.open_tab(table("orders"));
    let term = wt.open_tab_beside(orders, agent("agent-1"), SplitSide::Right);
    let users = wt.open_tab(table("users"));
    wt.activate_tab(term);
    assert_eq!(wt.shown_tabs(), vec![orders, term]);

    assert!(wt.activate_tab(users));
    assert_eq!(wt.shown_tabs(), vec![users]);
    assert_eq!(wt.active_tab(), Some(users));
    assert!(wt.activate_tab(orders));
    assert_eq!(wt.shown_tabs(), vec![orders, term]);
    assert_eq!(wt.active_tab(), Some(orders));
    assert_eq!(
        layout_panes(&wt),
        vec![vec![orders, term], vec![users]],
        "activating never moves a pane"
    );
    assert_eq!(wt.tabs.len(), 3, "activating never closes a tab");

    assert!(!wt.activate_tab(TabId(999)), "unknown tab is a no-op");
    assert_eq!(wt.active_tab(), Some(orders));
    assert_layout_valid(&wt);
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
        file: None,
    });
    wt.set_draft(query, "SELECT 1".into());
    wt.open_tab(agent("agent-1"));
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
    prefs.toggle_explorer();
    prefs.toggle_right_dock();
    assert!(prefs.explorer_collapsed && !prefs.right_panel_open);
    assert_eq!(snapshot(&ws), before);
    prefs.toggle_explorer();
    prefs.toggle_right_dock();
    assert_eq!(prefs, UiPrefs::default());

    assert_eq!(snapshot(&ws), before);
    let a = ws.worktree(&db_a).expect("db_a");
    assert_eq!(a.live_agents, vec!["agent-1".to_string()]);
    assert!(a.tabs.iter().any(|t| t.kind
        == TabKind::Query {
            draft: "SELECT 1".into(),
            saved: None,
            file: None,
        }));
    assert_eq!(ws.active_worktree_key(), Some(&db_a));
}

/// Explorer collapse and right dock visibility are independent of connection selection.
#[test]
fn explorer_and_right_dock_toggle_independently_of_selection() {
    let mut ws = WorkspaceState::default();
    let mut prefs = UiPrefs::default();

    assert!(!prefs.explorer_collapsed);
    assert!(prefs.right_panel_open);

    ws.select_connection("conn-1");
    assert!(!prefs.explorer_collapsed);
    assert!(prefs.right_panel_open);

    prefs.toggle_explorer();
    prefs.toggle_right_dock();
    assert!(prefs.explorer_collapsed);
    assert!(!prefs.right_panel_open);

    ws.forget_connection("conn-1");
    assert!(prefs.explorer_collapsed);
    assert!(!prefs.right_panel_open);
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
    assert_eq!(wt.active_tab(), Some(tab));
    assert_eq!(wt.tabs.len(), 2);

    let scratch = wt.open_tab(TabKind::Query {
        draft: "SELECT 2".into(),
        saved: None,
        file: None,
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
            file: None,
        }
    );
    assert_eq!(wt.query_link(scratch), Some("q2"));
}

fn sizes_of(node: &SplitNode) -> Vec<f32> {
    match node {
        SplitNode::Split { sizes, .. } => sizes.clone(),
        SplitNode::Leaf(_) => panic!("expected a split"),
    }
}

fn assert_close(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len(), "{actual:?} vs {expected:?}");
    for (a, e) in actual.iter().zip(expected) {
        assert!((a - e).abs() < 1e-5, "{actual:?} vs {expected:?}");
    }
}

#[test]
fn split_right_of_another_pane_creates_a_sibling_with_half_the_ratio() {
    let mut wt = WorktreeState::default();
    let users = wt.open_tab(table("users"));
    let orders = wt.open_tab(table("orders"));
    let layout = wt.layouts().layout_of(users).unwrap();
    assert!(wt.can_split(orders, users));
    assert!(wt.split_tab(orders, users, SplitSide::Right));
    match root(&wt, layout) {
        SplitNode::Split { axis, sizes, .. } => {
            assert_eq!(*axis, SplitAxis::Horizontal);
            assert_close(sizes, &[0.5, 0.5]);
        }
        other => panic!("expected a split, got {other:?}"),
    }
    assert_eq!(
        layout_panes(&wt),
        vec![vec![users, orders]],
        "the emptied layout of `orders` is gone"
    );
    assert_eq!(wt.active_tab(), Some(orders));
    assert_layout_valid(&wt);
}

#[test]
fn split_down_inside_a_horizontal_split_nests_a_vertical_split() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    wt.split_tab(c, a, SplitSide::Right);
    // `b` leaves its own layout for a new pane under `c`.
    assert!(wt.split_tab(b, c, SplitSide::Down));
    let layout = wt.layouts().layout_of(a).unwrap();
    match root(&wt, layout) {
        SplitNode::Split {
            axis: SplitAxis::Horizontal,
            sizes,
            children,
        } => {
            assert_close(sizes, &[0.5, 0.5]);
            assert!(matches!(children[0], SplitNode::Leaf(_)));
            match &children[1] {
                SplitNode::Split {
                    axis: SplitAxis::Vertical,
                    sizes,
                    ..
                } => assert_close(sizes, &[0.5, 0.5]),
                other => panic!("expected a vertical split, got {other:?}"),
            }
        }
        other => panic!("expected a horizontal split, got {other:?}"),
    }
    assert_eq!(layout_panes(&wt), vec![vec![a, c, b]]);
    assert_layout_valid(&wt);
}

#[test]
fn split_left_and_up_insert_before_target() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    wt.split_tab(b, a, SplitSide::Left);
    assert_eq!(layout_panes(&wt), vec![vec![b, a], vec![c]]);
    wt.split_tab(c, a, SplitSide::Up);
    assert_eq!(layout_panes(&wt), vec![vec![b, c, a]]);
    assert_layout_valid(&wt);
}

#[test]
fn split_same_axis_twice_halves_the_target_share() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    wt.split_tab(c, a, SplitSide::Right);
    wt.split_tab(b, a, SplitSide::Right);
    assert_eq!(layout_panes(&wt), vec![vec![a, b, c]]);
    let layout = wt.layouts().layout_of(a).unwrap();
    assert_close(&sizes_of(root(&wt, layout)), &[0.25, 0.25, 0.5]);
    assert_layout_valid(&wt);
}

#[test]
fn splitting_a_pane_beside_itself_is_a_noop() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let before = wt.clone();
    assert!(!wt.can_split(a, a));
    assert!(!wt.split_tab(a, a, SplitSide::Right));
    assert_eq!(wt, before);
}

#[test]
fn moving_the_last_pane_out_removes_its_layout_and_collapses() {
    let mut wt = WorktreeState::default();
    let (tabs, left) = side_by_side(&mut wt, &["a", "b"]);
    let (a, b) = (tabs[0], tabs[1]);
    // Out of the split into its own layout: the split collapses to `a`.
    assert!(wt.move_to_new_layout(b, 0));
    assert_eq!(layout_panes(&wt), vec![vec![b], vec![a]]);
    assert_eq!(root(&wt, left), &SplitNode::Leaf(a));
    assert_eq!(wt.active_tab(), Some(b));
    assert_layout_valid(&wt);
    // Back into `left`, right of its focused pane: `b`'s emptied layout goes.
    assert!(wt.move_to_layout(b, left));
    assert_eq!(layout_panes(&wt), vec![vec![a, b]]);
    assert_eq!(wt.active_tab(), Some(b));
    assert_eq!(wt.shown_tabs(), vec![a, b]);
    assert!(!wt.move_to_layout(b, left), "already there");
    assert_layout_valid(&wt);
}

#[test]
fn reorder_layout_moves_a_tab_of_the_tab_row_and_clamps() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    let lc = wt.layouts().layout_of(c).unwrap();
    wt.activate_tab(a);
    assert!(wt.reorder_layout(lc, 0));
    assert_eq!(layout_panes(&wt), vec![vec![c], vec![a], vec![b]]);
    assert!(wt.reorder_layout(lc, 99), "index clamps to the end");
    assert_eq!(layout_panes(&wt), vec![vec![a], vec![b], vec![c]]);
    assert_eq!(
        wt.active_tab(),
        Some(a),
        "reordering keeps the active layout"
    );
    assert_layout_valid(&wt);
}

/// Review Focus 3: a drop that lands after its tab or layout is gone changes nothing.
#[test]
fn stale_ids_are_noops() {
    let mut wt = WorktreeState::default();
    let (tabs, layout) = side_by_side(&mut wt, &["a", "b"]);
    let a = tabs[0];
    let before = wt.clone();
    assert!(!wt.move_to_layout(TabId(999), layout));
    assert!(!wt.move_to_layout(a, LayoutId(999)));
    assert!(!wt.move_to_new_layout(TabId(999), 0));
    assert!(!wt.split_tab(TabId(999), a, SplitSide::Down));
    assert!(!wt.split_tab(a, TabId(999), SplitSide::Down));
    assert!(!wt.activate_layout(LayoutId(999)));
    assert!(!wt.reorder_layout(LayoutId(999), 0));
    assert!(!wt.set_divider(LayoutId(999), &[], 0, 0.3));
    assert!(!wt.set_divider(layout, &[0], 0, 0.3), "path into a leaf");
    assert!(
        !wt.set_divider(layout, &[], 1, 0.3),
        "no divider after the last child"
    );
    assert!(wt.close_layout(LayoutId(999)).is_empty());
    assert_eq!(wt, before);
}

/// Review Focus 4: dragging a divider to the extreme clamps, never a zero-size pane.
#[test]
fn set_divider_moves_only_the_two_neighbours_and_clamps() {
    let mut wt = WorktreeState::default();
    let (_, layout) = side_by_side(&mut wt, &["a", "b", "c"]);
    assert!(wt.set_divider(layout, &[], 0, 0.6));
    assert_close(&sizes_of(root(&wt, layout)), &[0.6, 0.15, 0.25]);
    assert!(wt.set_divider(layout, &[], 0, 0.74));
    assert_close(&sizes_of(root(&wt, layout)), &[0.65, 0.1, 0.25]);
    assert!(wt.set_divider(layout, &[], 0, -1.0));
    assert_close(&sizes_of(root(&wt, layout)), &[0.1, 0.65, 0.25]);
    assert_eq!(MIN_PANE_RATIO, 0.1);
    assert_layout_valid(&wt);
}

#[test]
fn opening_an_object_beside_a_pane_adds_a_second_pane() {
    let mut wt = WorktreeState::default();
    let first = wt.open_object("orders".into());
    let agent_pane = wt.open_tab(agent("s1"));
    let layout_b = wt.layouts().active().unwrap();
    let new = wt.open_tab_beside(agent_pane, table("orders"), SplitSide::Right);
    assert_ne!(new, first);
    let orders = wt
        .tabs
        .iter()
        .filter(|t| matches!(&t.kind, TabKind::Table { object, .. } if object == "orders"))
        .count();
    assert_eq!(orders, 2);
    assert_eq!(wt.layouts().active(), Some(layout_b));
    assert_eq!(wt.layouts().panes(layout_b), vec![agent_pane, new]);
    assert_layout_valid(&wt);
}

#[test]
fn open_tab_beside_targets_the_pane_and_falls_back_when_gone() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let q = wt.open_tab_beside(a, table("q"), SplitSide::Down);
    assert_eq!(layout_panes(&wt), vec![vec![a, q], vec![b]]);
    assert_eq!(wt.active_tab(), Some(q), "focused, its layout active");
    let layout = wt.layouts().layout_of(a).unwrap();
    assert!(matches!(
        root(&wt, layout),
        SplitNode::Split {
            axis: SplitAxis::Vertical,
            ..
        }
    ));

    let r = wt.open_tab_beside(TabId(999), table("r"), SplitSide::Right);
    assert_eq!(
        layout_panes(&wt),
        vec![vec![a, q], vec![b], vec![r]],
        "falls back to a new layout"
    );
    assert_eq!(wt.active_tab(), Some(r));
    assert_layout_valid(&wt);
}

#[test]
fn other_tabs_lists_the_rest_of_the_layout() {
    let mut wt = WorktreeState::default();
    let (tabs, _) = side_by_side(&mut wt, &["a", "b", "c"]);
    let d = wt.open_tab(table("d"));
    assert_eq!(wt.other_tabs(tabs[1]), vec![tabs[0], tabs[2]]);
    assert!(wt.other_tabs(d).is_empty());
    assert!(wt.other_tabs(TabId(999)).is_empty());
}

#[test]
fn close_layout_returns_every_agent_session() {
    let mut wt = WorktreeState::default();
    let s1 = wt.open_tab(agent("s1"));
    wt.open_tab_beside(s1, table("users"), SplitSide::Right);
    wt.open_tab_beside(s1, agent("s2"), SplitSide::Down);
    // Another layout shares s3, so closing this one's s3 pane revokes nothing.
    wt.open_tab_beside(s1, agent("s3"), SplitSide::Down);
    let kept = wt.open_tab(agent("s3"));
    let layout = wt.layouts().layout_of(s1).unwrap();

    assert_eq!(
        wt.close_layout(layout),
        vec!["s1".to_string(), "s2".to_string()]
    );
    assert_eq!(layout_panes(&wt), vec![vec![kept]]);
    assert_eq!(wt.tabs.len(), 1);
    assert_eq!(wt.live_agents, vec!["s3".to_string()]);
    assert_eq!(wt.active_tab(), Some(kept));
    assert_layout_valid(&wt);
}

#[test]
fn layout_lead_prefers_the_first_agent_pane() {
    let mut wt = WorktreeState::default();
    let users = wt.open_tab(table("users"));
    let layout = wt.layouts().layout_of(users).unwrap();
    assert_eq!(
        wt.layout_lead(layout),
        Some(users),
        "no agent: the first pane"
    );
    let s1 = wt.open_tab_beside(users, agent("s1"), SplitSide::Right);
    wt.open_tab_beside(users, agent("s2"), SplitSide::Down);
    // Layout order: users, s2 (under users), then s1.
    assert_eq!(wt.layout_lead(layout), Some(wt.layouts().panes(layout)[1]));
    assert_ne!(wt.layout_lead(layout), Some(s1));
    assert_eq!(wt.layout_lead(LayoutId(999)), None);
}

/// Final review: a drop target recorded for one place (e.g. a tab-row item scrolled out from
/// under the pointer) must not apply when the drop lands somewhere else.
#[test]
fn a_drop_only_applies_where_it_landed() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let la = wt.layouts().layout_of(a).unwrap();
    let before = wt.clone();
    assert!(!wt.drop_tab(b, DropTarget::Layout(la), DropAnchor::Pane(a)));
    assert!(!wt.drop_tab(b, DropTarget::NewLayout(0), DropAnchor::Pane(a)));
    assert!(!wt.drop_tab(
        b,
        DropTarget::Pane(a, PaneDrop::Edge(SplitSide::Right)),
        DropAnchor::TabRow
    ));
    assert!(!wt.drop_tab(
        b,
        DropTarget::Pane(a, PaneDrop::Edge(SplitSide::Right)),
        DropAnchor::Pane(b)
    ));
    assert_eq!(wt, before);

    // Landing where the target names applies it.
    assert!(wt.drop_tab(b, DropTarget::Layout(la), DropAnchor::TabRow));
    assert_eq!(layout_panes(&wt), vec![vec![a, b]]);
    assert!(wt.drop_tab(b, DropTarget::NewLayout(0), DropAnchor::TabRow));
    assert_eq!(layout_panes(&wt), vec![vec![b], vec![a]]);
    assert_layout_valid(&wt);
}

#[test]
fn dropping_a_pane_on_the_tab_row_gives_it_its_own_tab() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let p = wt.open_tab(table("p"));
    let la = wt.layouts().layout_of(a).unwrap();
    assert!(wt.drop_tab(
        p,
        DropTarget::Pane(a, PaneDrop::Edge(SplitSide::Right)),
        DropAnchor::Pane(a)
    ));
    assert_eq!(layout_panes(&wt), vec![vec![a, p]]);
    assert!(wt.drop_tab(p, DropTarget::NewLayout(9), DropAnchor::TabRow));
    assert_eq!(layout_panes(&wt), vec![vec![a], vec![p]]);
    assert_eq!(wt.layouts().layout_of(a), Some(la));
    assert_layout_valid(&wt);
}

#[test]
fn pane_drops_split_at_an_edge_and_ignore_the_center() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let down = DropTarget::Pane(a, PaneDrop::Edge(SplitSide::Down));
    assert!(wt.drop_tab(b, down, DropAnchor::Pane(a)));
    assert_eq!(layout_panes(&wt), vec![vec![a, b]]);
    assert_eq!(wt.active_tab(), Some(b));
    let before = wt.clone();
    let center = DropTarget::Pane(b, PaneDrop::Center);
    assert!(!wt.drop_tab(a, center, DropAnchor::Pane(b)));
    assert_eq!(wt, before);
    assert_layout_valid(&wt);
}

/// Final review: repeated splits beside the same pane must keep every pane resizable.
#[test]
fn repeated_splits_never_shrink_a_pane_below_the_minimum() {
    let mut wt = WorktreeState::default();
    let first = wt.open_tab(table("t0"));
    let tabs: Vec<TabId> = (1..6)
        .map(|i| wt.open_tab(table(&format!("t{i}"))))
        .collect();
    for tab in tabs.iter().rev() {
        wt.split_tab(*tab, first, SplitSide::Right);
    }
    let layout = wt.layouts().layout_of(first).unwrap();
    let sizes = sizes_of(root(&wt, layout));
    assert_eq!(sizes.len(), 6);
    assert!(
        sizes.iter().all(|s| *s >= MIN_PANE_RATIO - 1e-5),
        "{sizes:?}"
    );
    assert_layout_valid(&wt);
    // Every divider can still move.
    for i in 0..5 {
        let before = sizes_of(root(&wt, layout));
        let offset: f32 = before[..i].iter().sum();
        assert!(wt.set_divider(layout, &[], i, offset + before[i] + 0.02));
        assert_ne!(sizes_of(root(&wt, layout)), before, "divider {i} is stuck");
    }
}

#[test]
fn open_new_table_and_replace_tab_with_table_preserves_id_layout_and_position() {
    let mut wt = WorktreeState::default();
    let users = wt.open_tab(table("users"));
    let new_tbl = wt.open_new_table(Some("public".into()));
    let logs = wt.open_tab(table("logs"));
    let orders = wt.open_tab(table("orders"));

    let new_tab = wt.tabs.iter().find(|t| t.id == new_tbl).unwrap();
    assert_eq!(new_tab.title, "New Table");
    assert_eq!(
        new_tab.kind,
        TabKind::NewTable {
            schema: Some("public".into()),
        }
    );

    assert!(wt.split_tab(new_tbl, users, SplitSide::Right));
    wt.activate_tab(new_tbl);
    assert_eq!(
        layout_panes(&wt),
        vec![vec![users, new_tbl], vec![logs], vec![orders]]
    );
    let layout = wt.layouts().layout_of(new_tbl);

    assert!(wt.replace_tab_with_table(new_tbl, "public.invoices".into()));
    let replaced = wt.tabs.iter().find(|t| t.id == new_tbl).unwrap();
    assert_eq!(replaced.title, "public.invoices");
    assert_eq!(
        replaced.kind,
        TabKind::Table {
            object: "public.invoices".into(),
            jump: None,
        }
    );
    assert_eq!(
        layout_panes(&wt),
        vec![vec![users, new_tbl], vec![logs], vec![orders]]
    );
    assert_eq!(wt.layouts().layout_of(new_tbl), layout);
    assert_eq!(wt.active_tab(), Some(new_tbl));
    assert_layout_valid(&wt);

    // Non-NewTable and unknown TabIds are untouched.
    let snapshot = wt.clone();
    assert!(!wt.replace_tab_with_table(users, "other".into()));
    assert!(!wt.replace_tab_with_table(TabId(999), "other".into()));
    assert_eq!(wt, snapshot);

    // Schema None also opens as "New Table".
    let bare = wt.open_new_table(None);
    let bare_tab = wt.tabs.iter().find(|t| t.id == bare).unwrap();
    assert_eq!(bare_tab.title, "New Table");
    assert_eq!(bare_tab.kind, TabKind::NewTable { schema: None });
}

/// Review Focus #5: renaming an object updates plain Table, jump Table, and Schema tabs,
/// leaving unrelated tabs untouched.
#[test]
fn rename_object_tabs_updates_matching_table_jump_and_schema_tabs() {
    let mut wt = WorktreeState::default();
    let plain = wt.open_object("public.orders".into());
    let jump = wt.open_jump(
        "public.orders".into(),
        "\"id\" = 1".into(),
        "orders · id = 1".into(),
    );
    let schema = wt.open_tab(TabKind::Schema {
        object: "public.orders".into(),
    });
    let other_table = wt.open_object("public.users".into());
    let other_jump = wt.open_jump(
        "public.order_items".into(),
        "\"order_id\" = 1".into(),
        "order_items · order_id = 1".into(),
    );
    let other_schema = wt.open_tab(TabKind::Schema {
        object: "public.users".into(),
    });
    let query = wt.open_tab(TabKind::Query {
        draft: "SELECT * FROM public.orders".into(),
        saved: None,
        file: None,
    });

    let updated = wt.rename_object_tabs("public.orders", "public.invoices");
    assert_eq!(updated, vec![plain, jump, schema]);

    let tab = |id| wt.tabs.iter().find(|t| t.id == id).unwrap();
    assert_eq!(tab(plain).title, "public.invoices");
    assert_eq!(
        tab(plain).kind,
        TabKind::Table {
            object: "public.invoices".into(),
            jump: None,
        }
    );
    assert_eq!(tab(jump).title, "invoices · id = 1");
    assert_eq!(
        tab(jump).kind,
        TabKind::Table {
            object: "public.invoices".into(),
            jump: Some("\"id\" = 1".into()),
        }
    );
    assert_eq!(tab(schema).title, "public.invoices");
    assert_eq!(
        tab(schema).kind,
        TabKind::Schema {
            object: "public.invoices".into(),
        }
    );

    // Unrelated tabs stay untouched.
    assert_eq!(tab(other_table).title, "public.users");
    assert_eq!(tab(other_jump).title, "order_items · order_id = 1");
    assert_eq!(tab(other_schema).title, "public.users");
    assert_eq!(tab(query).title, "Query");

    // Bare (SQLite/MySQL) object rename also updates jump titles cleanly.
    let bare_jump = wt.open_jump("items".into(), "\"id\" = 5".into(), "items · id = 5".into());
    assert_eq!(
        wt.rename_object_tabs("items", "line_items"),
        vec![bare_jump]
    );
    let tab = |id| wt.tabs.iter().find(|t| t.id == id).unwrap();
    assert_eq!(tab(bare_jump).title, "line_items · id = 5");
}

#[test]
fn close_object_tabs_closes_matching_and_keeps_unrelated_with_valid_active_tab() {
    let mut wt = WorktreeState::default();
    let t1 = wt.open_object("public.orders".into());
    let t2 = wt.open_jump(
        "public.orders".into(),
        "\"id\" = 1".into(),
        "orders · id = 1".into(),
    );
    let t3 = wt.open_tab(TabKind::Schema {
        object: "public.orders".into(),
    });
    let users = wt.open_object("public.users".into());
    let archive = wt.open_object("public.orders_archive".into());

    assert!(wt.split_tab(t2, t1, SplitSide::Right));
    wt.activate_tab(t2);

    let closed = wt.close_object_tabs("public.orders");
    assert_eq!(closed, vec![t1, t2, t3]);
    let remaining: Vec<TabId> = wt.tabs.iter().map(|t| t.id).collect();
    assert_eq!(remaining, vec![users, archive]);
    assert!(wt.active_tab().is_some());
    assert_layout_valid(&wt);
}

#[test]
fn open_er_diagram_deduplicates_per_schema_and_updates_schema() {
    let mut wt = WorktreeState::default();
    let public_id = wt.open_er_diagram(Some("public".into()));
    let tab = wt.tabs.iter().find(|t| t.id == public_id).unwrap();
    assert_eq!(tab.title, "ER · public");
    assert_eq!(
        tab.kind,
        TabKind::ErDiagram {
            schema: Some("public".into()),
        }
    );
    assert_eq!(wt.active_tab(), Some(public_id));

    let users = wt.open_object("users".into());
    assert_eq!(wt.active_tab(), Some(users));

    assert_eq!(wt.open_er_diagram(Some("public".into())), public_id);
    assert_eq!(wt.tabs.len(), 2);
    assert_eq!(wt.active_tab(), Some(public_id));

    let analytics_id = wt.open_er_diagram(Some("analytics".into()));
    assert_ne!(analytics_id, public_id);
    assert_eq!(wt.tabs.len(), 3);
    let analytics_tab = wt.tabs.iter().find(|t| t.id == analytics_id).unwrap();
    assert_eq!(analytics_tab.title, "ER · analytics");
    assert_eq!(
        analytics_tab.kind,
        TabKind::ErDiagram {
            schema: Some("analytics".into()),
        }
    );

    let bare_id = wt.open_er_diagram(None);
    assert_ne!(bare_id, public_id);
    assert_ne!(bare_id, analytics_id);
    assert_eq!(wt.tabs.len(), 4);
    assert_eq!(
        wt.tabs.iter().find(|t| t.id == bare_id).unwrap().title,
        "ER Diagram"
    );
    assert_eq!(wt.open_er_diagram(None), bare_id);
    assert_eq!(wt.tabs.len(), 4);

    wt.set_er_diagram_schema(bare_id, Some("reporting".into()));
    let updated = wt.tabs.iter().find(|t| t.id == bare_id).unwrap();
    assert_eq!(updated.title, "ER · reporting");
    assert_eq!(
        updated.kind,
        TabKind::ErDiagram {
            schema: Some("reporting".into()),
        }
    );

    wt.set_er_diagram_schema(bare_id, None);
    let cleared = wt.tabs.iter().find(|t| t.id == bare_id).unwrap();
    assert_eq!(cleared.title, "ER Diagram");
    assert_eq!(cleared.kind, TabKind::ErDiagram { schema: None });

    let before = wt.clone();
    wt.set_er_diagram_schema(users, Some("ignored".into()));
    wt.set_er_diagram_schema(TabId(999), Some("ignored".into()));
    assert_eq!(wt, before);
    assert_layout_valid(&wt);
}

#[test]
fn open_compare_sync_is_singleton_per_worktree_and_cleans_up_on_close() {
    let mut wt = WorktreeState::default();
    let compare_id = wt.open_compare_sync();
    let tab = wt.tabs.iter().find(|t| t.id == compare_id).unwrap();
    assert_eq!(tab.title, "Compare & Sync");
    assert_eq!(tab.kind, TabKind::CompareSync);
    assert_eq!(wt.active_tab(), Some(compare_id));

    let users = wt.open_object("users".into());
    assert_eq!(wt.active_tab(), Some(users));

    assert_eq!(wt.open_compare_sync(), compare_id);
    assert_eq!(wt.tabs.len(), 2);
    assert_eq!(wt.active_tab(), Some(compare_id));
    assert_layout_valid(&wt);

    assert_eq!(wt.close_tab(compare_id), None);
    assert_eq!(wt.tabs.len(), 1);
    assert_eq!(wt.active_tab(), Some(users));
    assert!(!wt.tabs.iter().any(|t| t.kind == TabKind::CompareSync));
    assert_layout_valid(&wt);

    let reopened_id = wt.open_compare_sync();
    assert_ne!(reopened_id, compare_id);
    assert_eq!(wt.tabs.len(), 2);
    assert_eq!(wt.active_tab(), Some(reopened_id));
    assert_layout_valid(&wt);
}

fn slugify(signature: &str) -> RoutineInfo {
    RoutineInfo {
        kind: RoutineKind::Function,
        schema: Some("public".into()),
        name: "slugify".into(),
        signature: Some(signature.into()),
        table: None,
    }
}

#[test]
fn open_routine_dedupes_by_signature() {
    let mut wt = WorktreeState::default();
    let first = wt.open_routine(slugify("text"));
    assert_eq!(wt.tabs[0].title, "slugify");
    assert_eq!(
        wt.tabs[0].kind,
        TabKind::Routine {
            routine: slugify("text")
        }
    );

    let other = wt.open_object("users".into());
    assert_eq!(wt.open_routine(slugify("text")), first);
    assert_eq!(wt.tabs.len(), 2);
    assert_eq!(wt.active_tab(), Some(first));
    assert_ne!(other, first);

    let overload = wt.open_routine(slugify("text, integer"));
    assert_ne!(overload, first);
    assert_eq!(wt.tabs.len(), 3);
    assert_layout_valid(&wt);
}

/// Review Focus #2: switching to another connection clears any foreign active worktree
/// without dropping its opened worktree state; re-selecting the already-selected connection
/// leaves its active worktree untouched.
#[test]
fn switching_to_unloaded_connection_clears_foreign_active_worktree_without_dropping_tabs() {
    let db_a = WorktreeKey::new("conn-1", "db_a");
    let mut ws = WorkspaceState::default();
    ws.select_worktree(db_a.clone());
    let orders = ws.worktree_mut(&db_a).open_tab(table("orders"));
    let agent_tab = ws.worktree_mut(&db_a).open_tab(agent("agent-1"));

    // Selecting the already-active connection preserves the active worktree.
    ws.select_connection("conn-1");
    assert_eq!(ws.selected_connection(), Some("conn-1"));
    assert_eq!(ws.active_worktree_key(), Some(&db_a));

    // Switching to another connection clears the foreign active worktree while keeping tabs.
    ws.select_connection("conn-2");
    assert_eq!(ws.selected_connection(), Some("conn-2"));
    assert!(ws.active_worktree().is_none());
    assert_eq!(ws.active_worktree_key(), None);
    let kept = ws.worktree(&db_a).expect("conn-1/db_a state preserved");
    assert_eq!(kept.tabs.len(), 2);
    assert_eq!(kept.tabs[0].id, orders);
    assert_eq!(kept.tabs[1].id, agent_tab);

    // Returning to conn-1 resolves db_a as the initial worktree.
    assert_eq!(
        ws.resolve_initial_worktree("conn-1", None, &["other".into(), "db_a".into()]),
        Some(db_a)
    );
}

#[test]
fn resolve_initial_worktree_priority() {
    let mut ws = WorkspaceState::default();
    let dbs: Vec<String> = vec!["alpha".into(), "beta".into(), "gamma".into()];

    // Empty database list returns None regardless of default or history.
    assert_eq!(
        ws.resolve_initial_worktree("conn-1", Some("beta"), &[]),
        None
    );

    // No history, no default -> first database.
    assert_eq!(
        ws.resolve_initial_worktree("conn-1", None, &dbs),
        Some(WorktreeKey::new("conn-1", "alpha"))
    );

    // Empty default_database or missing default_database falls back to first.
    assert_eq!(
        ws.resolve_initial_worktree("conn-1", Some(""), &dbs),
        Some(WorktreeKey::new("conn-1", "alpha"))
    );
    assert_eq!(
        ws.resolve_initial_worktree("conn-1", Some("missing"), &dbs),
        Some(WorktreeKey::new("conn-1", "alpha"))
    );

    // Valid default_database wins over first.
    assert_eq!(
        ws.resolve_initial_worktree("conn-1", Some("beta"), &dbs),
        Some(WorktreeKey::new("conn-1", "beta"))
    );

    // last_database recorded via select_worktree beats default_database.
    ws.select_worktree(WorktreeKey::new("conn-1", "gamma"));
    assert_eq!(
        ws.resolve_initial_worktree("conn-1", Some("beta"), &dbs),
        Some(WorktreeKey::new("conn-1", "gamma"))
    );

    // If last_database is no longer in dbs, fall back to default_database.
    assert_eq!(
        ws.resolve_initial_worktree("conn-1", Some("beta"), &["alpha".into(), "beta".into()]),
        Some(WorktreeKey::new("conn-1", "beta"))
    );

    // Deleting a connection clears its last_database entry too.
    ws.forget_connection("conn-1");
    assert_eq!(
        ws.resolve_initial_worktree("conn-1", Some("beta"), &dbs),
        Some(WorktreeKey::new("conn-1", "beta"))
    );
}

#[test]
fn open_connection_hub_preserves_worktrees() {
    let db_a = WorktreeKey::new("conn-1", "db_a");
    let db_b = WorktreeKey::new("conn-2", "db_b");
    let mut ws = WorkspaceState::default();
    ws.select_worktree(db_a.clone());
    ws.worktree_mut(&db_a).open_tab(agent("agent-1"));
    ws.select_worktree(db_b.clone());
    ws.worktree_mut(&db_b).open_tab(table("orders"));
    let count_before = ws.worktrees().count();

    ws.open_connection_hub();
    assert_eq!(ws.selected_connection(), None);
    assert_eq!(ws.active_worktree_key(), None);
    assert_eq!(ws.worktrees().count(), count_before);
    assert_eq!(
        ws.worktree(&db_a).map(|wt| wt.live_agents.clone()),
        Some(vec!["agent-1".to_string()])
    );
    assert_eq!(ws.worktree(&db_b).map(|wt| wt.tabs.len()), Some(1));
}

#[test]
fn right_dock_toggles_and_switches_tabs() {
    let mut dock = RightDockState::default();
    assert!(!dock.open);
    assert_eq!(dock.tab, RightDockTab::Inspector);

    dock.toggle();
    assert!(dock.open);

    dock.toggle_tab(RightDockTab::Inspector);
    assert!(!dock.open);

    dock.toggle_tab(RightDockTab::Approvals);
    assert!(dock.open);
    assert_eq!(dock.tab, RightDockTab::Approvals);

    dock.open_tab(RightDockTab::Inspector);
    assert_eq!(dock.tab, RightDockTab::Inspector);

    dock.close();
    assert!(!dock.open);
}

#[test]
fn right_dock_tab_keys_round_trip() {
    for t in RightDockTab::ALL {
        assert_eq!(RightDockTab::from_key(t.key()), Some(t));
    }
    assert_eq!(RightDockTab::from_key("x"), None);
    assert_eq!(RightDockTab::from_key("database"), Some(RightDockTab::Inspector));
    assert_eq!(RightDockTab::default(), RightDockTab::Inspector);
}

#[test]
fn target_worktree_selection_before_select_connection_skips_default_db() {
    let db1_default = WorktreeKey::new("conn-1", "db_default");
    let db2_other = WorktreeKey::new("conn-2", "db_secondary");
    let db2_default = WorktreeKey::new("conn-2", "db_primary");
    let mut ws = WorkspaceState::default();
    ws.select_worktree(db1_default.clone());

    // Simulate `show_worktree`: select target worktree first, then sync connection selection.
    ws.select_worktree(db2_other.clone());
    ws.select_connection("conn-2");

    assert_eq!(ws.selected_connection(), Some("conn-2"));
    assert_eq!(ws.active_worktree_key(), Some(&db2_other));
    assert!(ws.worktree(&db1_default).is_some());
    assert!(ws.worktree(&db2_default).is_none());
    // When `maybe_activate_initial_worktree` checks `active_worktree_key().is_some()` or even
    // resolves initial worktree for conn-2, `db2_other` wins over `db_primary`.
    assert_eq!(
        ws.resolve_initial_worktree(
            "conn-2",
            Some("db_primary"),
            &["db_primary".into(), "db_secondary".into()]
        ),
        Some(db2_other)
    );
}

#[test]
fn close_tab_of_focused_pane_uses_focus_history() {
    let mut wt = WorktreeState::default();
    let (tabs, _) = side_by_side(&mut wt, &["a", "b", "c"]);
    let (a, b, c) = (tabs[0], tabs[1], tabs[2]);
    wt.activate_tab(a);
    wt.activate_tab(c);
    wt.activate_tab(b);
    assert_eq!(wt.close_tab(b), None);
    assert_eq!(wt.active_tab(), Some(c), "back to the pane focused before");
    assert_layout_valid(&wt);
}

#[test]
fn placed_open_lands_beside_anchor() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    wt.pending_placement = Some((a, SplitSide::Right));
    let q = wt.open_tab(TabKind::Query {
        draft: String::new(),
        saved: None,
        file: None,
    });
    assert_eq!(wt.layouts().layout_of(q), wt.layouts().layout_of(a));
    assert_eq!(wt.shown_tabs(), vec![a, q]);
    assert_eq!(wt.active_tab(), Some(q));
    assert_eq!(wt.pending_placement, None);
    assert_layout_valid(&wt);
}

#[test]
fn placement_survives_agent_open() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    wt.pending_placement = Some((a, SplitSide::Right));
    wt.open_tab_for_agent(table("b"), None);
    assert_eq!(wt.pending_placement, Some((a, SplitSide::Right)));
}

#[test]
fn stale_placement_is_dropped() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let keep = wt.open_tab(table("k"));
    wt.pending_placement = Some((a, SplitSide::Down));
    wt.close_tab(a);
    let q = wt.open_tab(table("q"));
    assert_ne!(wt.layouts().layout_of(q), wt.layouts().layout_of(keep));
    assert_eq!(wt.pending_placement, None);
    assert_layout_valid(&wt);
}

#[test]
fn clear_placements_drops_every_worktree() {
    let mut ws = WorkspaceState::default();
    let (ka, kb) = (WorktreeKey::new("c", "a"), WorktreeKey::new("c", "b"));
    for k in [&ka, &kb] {
        let wt = ws.worktree_mut(k);
        let t = wt.open_tab(table("t"));
        wt.pending_placement = Some((t, SplitSide::Right));
    }
    ws.clear_placements();
    assert_eq!(ws.worktree(&ka).unwrap().pending_placement, None);
    assert_eq!(ws.worktree(&kb).unwrap().pending_placement, None);
}

#[test]
fn open_keyvalue_reuses_tab_for_same_pattern() {
    let mut wt = WorktreeState::default();
    let users = wt.open_keyvalue("user:*".into());
    assert_eq!(wt.tabs[0].kind, keyvalue("user:*"));
    assert_eq!(wt.tabs[0].title, "user:*");
    wt.set_selected_key(users, Some("user:42".into()));

    let sessions = wt.open_keyvalue("session:*".into());
    assert_ne!(sessions, users);
    assert_eq!(wt.active_tab(), Some(sessions));

    assert_eq!(wt.open_keyvalue("user:*".into()), users);
    assert_eq!(wt.tabs.len(), 2);
    assert_eq!(wt.active_tab(), Some(users));
    assert_eq!(
        wt.tabs[0].kind,
        TabKind::KeyValue {
            pattern: "user:*".into(),
            selected_key: Some("user:42".into()),
        },
        "the selection stays"
    );
    assert_layout_valid(&wt);
}

#[test]
fn set_selected_key_only_changes_keyvalue_tabs() {
    let mut wt = WorktreeState::default();
    let kv = wt.open_keyvalue("*".into());
    let orders = wt.open_object("orders".into());
    wt.set_selected_key(orders, Some("k".into()));
    assert_eq!(wt.tabs[1].kind, table("orders"));
    wt.set_selected_key(kv, Some("k".into()));
    wt.set_selected_key(kv, None);
    assert_eq!(wt.tabs[0].kind, keyvalue("*"));
}

#[test]
fn agent_open_uses_the_tab_for_the_data_model() {
    let model_of = |id: &str| match id {
        "mongo" => DataModel::Document,
        "redis" => DataModel::KeyValue,
        _ => DataModel::Tabular,
    };
    let document = TabKind::Document {
        object: "o".into(),
        initial_filter: None,
    };
    for (conn, kind) in [
        ("pg", table("o")),
        ("mongo", document),
        ("redis", keyvalue("o")),
        ("unknown", table("o")),
    ] {
        let key = WorktreeKey::new(conn, "db");
        let open = |session: Option<&str>| UiEvent::OpenObjectTab {
            worktree: key.clone(),
            object: "o".into(),
            agent_session_id: session.map(Into::into),
        };
        let mut ws = WorkspaceState::default();
        let wt = ws.worktree_mut(&key);
        wt.open_tab(TabKind::ServerDashboard);
        let term = wt.open_tab(agent("s1"));

        // Without an agent pane: a background layout, reused by the next open.
        for _ in 0..2 {
            ws.apply_ui_event(open(None), model_of);
            let wt = ws.worktree(&key).unwrap();
            assert_eq!(wt.tabs.len(), 3, "{conn}");
            assert_eq!(wt.tabs[2].kind, kind, "{conn}");
            assert_eq!(wt.active_tab(), Some(term), "{conn}: focus stays");
        }

        // From the agent's pane: a companion beside it, reused even with a selected key.
        for _ in 0..2 {
            ws.apply_ui_event(open(Some("s1")), model_of);
            let wt = ws.worktree_mut(&key);
            assert_eq!(wt.tabs.len(), 4, "{conn}");
            assert_eq!(wt.tabs[3].title, "o");
            let companion = wt.tabs[3].id;
            assert_eq!(wt.shown_tabs(), vec![term, companion], "{conn}");
            assert_eq!(wt.active_tab(), Some(term), "{conn}: focus stays");
            assert_layout_valid(wt);
            wt.set_selected_key(companion, Some("o:1".into()));
        }
    }
}
