use manta_app::state::{
    DropTarget, GroupId, MIN_PANE_RATIO, PaneDrop, RightDockState, RightDockTab, SplitAxis,
    SplitNode, SplitSide, TabGroup, TabId, TabKind, WorkspaceState, WorktreeState, pane_drop_zone,
};
use manta_app::ui::prefs::UiPrefs;
use manta_core::connection::WorktreeKey;
use manta_core::driver::{RoutineInfo, RoutineKind};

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

/// Every tab in exactly one group; groups non-empty and contain their `active`; `active_tab`
/// is its group's `active`; split sizes match children and sum to 1; non-root splits have at
/// least two children.
fn assert_layout_valid(wt: &WorktreeState) {
    fn walk(node: &SplitNode, root: bool, seen: &mut Vec<TabId>) {
        match node {
            SplitNode::Leaf(group) => {
                assert!(!group.tabs.is_empty(), "empty group {:?}", group.id);
                assert!(
                    group.tabs.contains(&group.active),
                    "group shows a foreign tab"
                );
                seen.extend(group.tabs.iter().copied());
            }
            SplitNode::Split {
                sizes, children, ..
            } => {
                assert_eq!(sizes.len(), children.len(), "one size per child");
                if !children.is_empty() {
                    let sum: f32 = sizes.iter().sum();
                    assert!((sum - 1.0).abs() < 1e-4, "sizes sum to {sum}");
                }
                assert!(
                    root || children.len() >= 2,
                    "non-root split with < 2 children"
                );
                children.iter().for_each(|c| walk(c, false, seen));
            }
        }
    }
    let mut seen = Vec::new();
    walk(&wt.split_root, true, &mut seen);
    let mut seen_sorted: Vec<u64> = seen.iter().map(|t| t.0).collect();
    seen_sorted.sort();
    let mut open: Vec<u64> = wt.tabs.iter().map(|t| t.id.0).collect();
    open.sort();
    assert_eq!(seen_sorted, open, "every open tab is in exactly one group");
    match wt.active_tab {
        Some(active) => {
            let group = wt.group_of(active).expect("focused tab has a group");
            assert_eq!(
                wt.group(group).unwrap().active,
                active,
                "focused tab is shown"
            );
        }
        None => assert!(wt.tabs.is_empty(), "tabs open but nothing focused"),
    }
}

/// Lays `groups` side by side (showing each group's last tab) with `sizes`. Tests only.
fn side_by_side(wt: &mut WorktreeState, groups: &[&[TabId]], sizes: &[f32]) -> Vec<GroupId> {
    let ids: Vec<GroupId> = (0..groups.len()).map(|i| GroupId(100 + i as u64)).collect();
    wt.split_root = SplitNode::Split {
        axis: SplitAxis::Horizontal,
        sizes: sizes.to_vec(),
        children: groups
            .iter()
            .zip(&ids)
            .map(|(tabs, id)| {
                SplitNode::Leaf(TabGroup {
                    id: *id,
                    tabs: tabs.to_vec(),
                    active: *tabs.last().unwrap(),
                })
            })
            .collect(),
    };
    wt.active_tab = Some(*groups[0].last().unwrap());
    ids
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
                }
            ),
            (agent_tab, agent("agent-1")),
        ]
    );
    assert_eq!(a.groups().len(), 1);
    assert_eq!(a.groups()[0].tabs, vec![orders, query, agent_tab]);
    assert_eq!(a.shown_tabs(), vec![agent_tab]);
    assert_layout_valid(a);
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
    let agent_tab = wt.open_tab(agent("agent-1"));
    assert_eq!(wt.live_agents, vec!["agent-1".to_string()]);

    assert_eq!(wt.close_tab(agent_tab), Some("agent-1".to_string()));
    assert!(wt.live_agents.is_empty());
    assert_eq!(wt.shown_tabs(), vec![query]);
    assert_eq!(wt.active_tab, Some(query));
    assert_layout_valid(&wt);

    assert_eq!(wt.close_tab(query), None);
    assert!(wt.tabs.is_empty());
    assert_eq!(wt.active_tab, None);
    assert_eq!(wt.split_root, SplitNode::default());
    assert_eq!(
        wt.close_tab(query),
        None,
        "closing an unknown tab is a no-op"
    );
}

#[test]
fn opening_never_splits_even_when_an_agent_is_shown() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(agent("s1"));
    let users = wt.open_object("users".into());
    assert_eq!(wt.groups().len(), 1);
    assert_eq!(wt.groups()[0].tabs, vec![a, users]);
    assert_eq!(wt.shown_tabs(), vec![users]);
    assert_eq!(wt.active_tab, Some(users));
    assert_eq!(
        wt.live_agents,
        vec!["s1".to_string()],
        "hidden agent stays live"
    );
    assert_layout_valid(&wt);
}

#[test]
fn close_shows_right_neighbour_else_left() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    wt.activate_tab(b);
    wt.close_tab(b);
    assert_eq!(wt.shown_tabs(), vec![c]);
    assert_eq!(wt.active_tab, Some(c));
    wt.close_tab(c);
    assert_eq!(wt.shown_tabs(), vec![a]);
    assert_eq!(wt.active_tab, Some(a));
    assert_layout_valid(&wt);
}

#[test]
fn closing_a_hidden_tab_keeps_the_shown_one() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    wt.close_tab(a);
    assert_eq!(wt.shown_tabs(), vec![b]);
    assert_eq!(wt.active_tab, Some(b));
    assert_layout_valid(&wt);
}

#[test]
fn closing_last_tab_of_a_group_removes_it_and_gives_its_ratio_to_the_previous_sibling() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    let ids = side_by_side(&mut wt, &[&[a], &[b], &[c]], &[0.5, 0.25, 0.25]);
    assert_layout_valid(&wt);

    wt.close_tab(c);
    match &wt.split_root {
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
    assert_eq!(
        wt.split_root,
        SplitNode::Leaf(TabGroup {
            id: ids[1],
            tabs: vec![b],
            active: b,
        })
    );
    assert_eq!(wt.active_tab, Some(b));
    assert_layout_valid(&wt);
}

#[test]
fn focus_moves_to_the_previous_group_when_the_focused_group_vanishes() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    side_by_side(&mut wt, &[&[a], &[b], &[c]], &[0.4, 0.3, 0.3]);
    wt.activate_tab(c);
    wt.close_tab(c);
    assert_eq!(wt.active_tab, Some(b));
    wt.activate_tab(a);
    wt.close_tab(a);
    assert_eq!(wt.active_tab, Some(b), "no previous group: the first one");
    assert_layout_valid(&wt);
}

/// Review Focus 1: closing a tab elsewhere never steals focus from the focused group.
#[test]
fn closing_a_tab_in_an_unfocused_group_keeps_focus() {
    let mut wt = WorktreeState::default();
    let users = wt.open_tab(table("users"));
    let orders = wt.open_tab(table("orders"));
    let term = wt.open_tab(agent("s1"));
    side_by_side(&mut wt, &[&[users, orders], &[term]], &[0.5, 0.5]);
    wt.activate_tab(term);

    wt.close_tab(orders);
    assert_eq!(wt.active_tab, Some(term));
    assert_eq!(wt.shown_tabs(), vec![users, term]);
    wt.close_tab(users);
    assert_eq!(wt.active_tab, Some(term));
    assert_eq!(wt.shown_tabs(), vec![term]);
    assert_layout_valid(&wt);
}

/// Review Focus 2: closing every tab leaves an empty root, not a phantom group.
#[test]
fn closing_every_tab_leaves_an_empty_root() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(agent("s1"));
    side_by_side(&mut wt, &[&[a, b], &[c]], &[0.5, 0.5]);
    for tab in [c, a, b] {
        wt.close_tab(tab);
        assert_layout_valid(&wt);
    }
    assert_eq!(wt.split_root, SplitNode::default());
    assert_eq!(wt.active_tab, None);
    assert!(wt.groups().is_empty());
    // A worktree emptied this way opens normally again.
    let d = wt.open_tab(table("d"));
    assert_eq!(wt.shown_tabs(), vec![d]);
    assert_layout_valid(&wt);
}

#[test]
fn open_object_activates_the_existing_tab_in_its_own_group() {
    let mut wt = WorktreeState::default();
    let users = wt.open_object("users".into());
    let term = wt.open_tab(agent("s1"));
    side_by_side(&mut wt, &[&[users], &[term]], &[0.5, 0.5]);
    wt.activate_tab(term);
    assert_eq!(wt.open_object("users".into()), users);
    assert_eq!(wt.active_tab, Some(users));
    assert_eq!(wt.shown_tabs(), vec![users, term], "nothing moved");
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
fn activate_tab_shows_the_tab_in_its_own_group_without_moving_it() {
    let mut wt = WorktreeState::default();
    let orders = wt.open_tab(table("orders"));
    let users = wt.open_tab(table("users"));
    let term = wt.open_tab(agent("agent-1"));
    side_by_side(&mut wt, &[&[orders, users], &[term]], &[0.5, 0.5]);
    wt.activate_tab(term);

    assert!(wt.activate_tab(orders));
    assert_eq!(wt.shown_tabs(), vec![orders, term]);
    assert_eq!(wt.active_tab, Some(orders));
    assert_eq!(
        wt.groups()[0].tabs,
        vec![orders, users],
        "activating never moves a tab"
    );
    assert_eq!(wt.tabs.len(), 3, "activating never closes a tab");

    assert!(!wt.activate_tab(TabId(999)), "unknown tab is a no-op");
    assert_eq!(wt.active_tab, Some(orders));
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

/// The worktree (database tree) column stays hidden when no connection is selected, appears
/// automatically once a connection is selected, and still honours explicit user collapse.
#[test]
fn worktree_column_hidden_until_connection_is_selected() {
    let mut ws = WorkspaceState::default();
    let mut prefs = UiPrefs::default();

    // Fresh startup: no connection selected -> hidden even though user hasn't collapsed it.
    assert!(!prefs.worktree_collapsed);
    assert!(!prefs.worktree_visible(ws.selected_connection().is_some()));

    // Selecting a connection shows the database tree column.
    ws.select_connection("conn-1");
    assert!(prefs.worktree_visible(ws.selected_connection().is_some()));

    // Explicit collapse still hides it while a connection is selected.
    prefs.toggle_worktree();
    assert!(!prefs.worktree_visible(ws.selected_connection().is_some()));

    // Reopening shows it again; forgetting the connection hides it once more.
    prefs.toggle_worktree();
    assert!(prefs.worktree_visible(ws.selected_connection().is_some()));
    ws.forget_connection("conn-1");
    assert!(!prefs.worktree_visible(ws.selected_connection().is_some()));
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

fn sizes_of(node: &SplitNode) -> Vec<f32> {
    match node {
        SplitNode::Split { sizes, .. } => sizes.clone(),
        SplitNode::Leaf(_) => panic!("expected a split"),
    }
}

fn group_tabs(wt: &WorktreeState) -> Vec<Vec<TabId>> {
    wt.groups().iter().map(|g| g.tabs.clone()).collect()
}

fn assert_close(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len(), "{actual:?} vs {expected:?}");
    for (a, e) in actual.iter().zip(expected) {
        assert!((a - e).abs() < 1e-5, "{actual:?} vs {expected:?}");
    }
}

#[test]
fn split_right_of_own_group_creates_a_sibling_with_half_the_ratio() {
    let mut wt = WorktreeState::default();
    let users = wt.open_tab(table("users"));
    let orders = wt.open_tab(table("orders"));
    let g = wt.group_of(users).unwrap();
    assert!(wt.can_split(orders, g));
    assert!(wt.split_tab(orders, g, SplitSide::Right));
    match &wt.split_root {
        SplitNode::Split { axis, sizes, .. } => {
            assert_eq!(*axis, SplitAxis::Horizontal);
            assert_close(sizes, &[0.5, 0.5]);
        }
        other => panic!("expected a split, got {other:?}"),
    }
    assert_eq!(group_tabs(&wt), vec![vec![users], vec![orders]]);
    assert_eq!(wt.active_tab, Some(orders));
    assert_layout_valid(&wt);
}

#[test]
fn split_down_inside_a_horizontal_split_nests_a_vertical_split() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    let g = wt.group_of(a).unwrap();
    wt.split_tab(c, g, SplitSide::Right);
    let right = wt.group_of(c).unwrap();
    // `b` leaves the left group for a new group under the right one.
    assert!(wt.split_tab(b, right, SplitSide::Down));
    match &wt.split_root {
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
    assert_eq!(group_tabs(&wt), vec![vec![a], vec![c], vec![b]]);
    assert_layout_valid(&wt);
}

#[test]
fn split_left_and_up_insert_before_target() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    let g = wt.group_of(a).unwrap();
    wt.split_tab(b, g, SplitSide::Left);
    assert_eq!(group_tabs(&wt), vec![vec![b], vec![a, c]]);
    wt.split_tab(c, g, SplitSide::Up);
    assert_eq!(group_tabs(&wt), vec![vec![b], vec![c], vec![a]]);
    assert_layout_valid(&wt);
}

#[test]
fn split_same_axis_twice_halves_the_target_share() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    let g = wt.group_of(a).unwrap();
    wt.split_tab(c, g, SplitSide::Right);
    wt.split_tab(b, g, SplitSide::Right);
    assert_eq!(group_tabs(&wt), vec![vec![a], vec![b], vec![c]]);
    assert_close(&sizes_of(&wt.split_root), &[0.25, 0.25, 0.5]);
    assert_layout_valid(&wt);
}

#[test]
fn splitting_the_only_tab_of_its_own_group_is_a_noop() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let g = wt.group_of(a).unwrap();
    let before = wt.clone();
    assert!(!wt.can_split(a, g));
    assert!(!wt.split_tab(a, g, SplitSide::Right));
    assert_eq!(wt, before);
}

#[test]
fn moving_the_last_tab_out_removes_the_source_group_and_collapses() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let left = wt.group_of(a).unwrap();
    wt.split_tab(b, left, SplitSide::Right);
    assert!(wt.move_tab(b, left, 0));
    assert_eq!(group_tabs(&wt), vec![vec![b, a]]);
    assert!(matches!(wt.split_root, SplitNode::Leaf(_)));
    assert_eq!(wt.active_tab, Some(b));
    assert_eq!(wt.shown_tabs(), vec![b]);
    assert_layout_valid(&wt);
}

#[test]
fn move_tab_reorders_within_a_group() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    let g = wt.group_of(a).unwrap();
    assert!(wt.move_tab(c, g, 0));
    assert_eq!(group_tabs(&wt), vec![vec![c, a, b]]);
    assert!(wt.move_tab(c, g, 99), "index clamps to the end");
    assert_eq!(group_tabs(&wt), vec![vec![a, b, c]]);
    assert_layout_valid(&wt);
}

/// Review Focus 3: a drop that lands after its tab or group is gone changes nothing.
#[test]
fn stale_ids_are_noops() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let g = wt.group_of(a).unwrap();
    wt.split_tab(b, g, SplitSide::Right);
    let before = wt.clone();
    assert!(!wt.move_tab(TabId(999), g, 0));
    assert!(!wt.move_tab(a, GroupId(999), 0));
    assert!(!wt.split_tab(TabId(999), g, SplitSide::Down));
    assert!(!wt.split_tab(a, GroupId(999), SplitSide::Down));
    assert!(!wt.focus_group(GroupId(999)));
    assert!(!wt.set_divider(&[0], 0, 0.3), "path into a leaf");
    assert!(
        !wt.set_divider(&[], 1, 0.3),
        "no divider after the last child"
    );
    assert_eq!(wt, before);
}

/// Review Focus 4: dragging a divider to the extreme clamps, never a zero-size pane.
#[test]
fn set_divider_moves_only_the_two_neighbours_and_clamps() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    side_by_side(&mut wt, &[&[a], &[b], &[c]], &[0.5, 0.25, 0.25]);
    assert!(wt.set_divider(&[], 0, 0.6));
    assert_close(&sizes_of(&wt.split_root), &[0.6, 0.15, 0.25]);
    assert!(wt.set_divider(&[], 0, 0.74));
    assert_close(&sizes_of(&wt.split_root), &[0.65, 0.1, 0.25]);
    assert!(wt.set_divider(&[], 0, -1.0));
    assert_close(&sizes_of(&wt.split_root), &[0.1, 0.65, 0.25]);
    assert_eq!(MIN_PANE_RATIO, 0.1);
    assert_layout_valid(&wt);
}

#[test]
fn open_tab_in_targets_the_group_and_falls_back_when_gone() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let left = wt.group_of(a).unwrap();
    wt.split_tab(b, left, SplitSide::Right);
    let right = wt.group_of(b).unwrap();
    assert!(wt.focus_group(left));
    assert_eq!(wt.active_tab, Some(a));

    let q = wt.open_tab_in(right, table("q"));
    assert_eq!(group_tabs(&wt), vec![vec![a], vec![b, q]]);
    assert_eq!(wt.active_tab, Some(q));

    wt.focus_group(left);
    let r = wt.open_tab_in(GroupId(999), table("r"));
    assert_eq!(
        group_tabs(&wt),
        vec![vec![a, r], vec![b, q]],
        "falls back to the active group"
    );
    assert_layout_valid(&wt);
}

#[test]
fn other_tabs_lists_the_rest_of_the_group() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    let g = wt.group_of(a).unwrap();
    wt.split_tab(c, g, SplitSide::Right);
    assert_eq!(wt.other_tabs(b), vec![a]);
    assert!(wt.other_tabs(c).is_empty());
    assert!(wt.other_tabs(TabId(999)).is_empty());
}

#[test]
fn pane_drop_zone_picks_the_nearest_edge_band_else_center() {
    let zone = |x, y| pane_drop_zone(x, y, 400.0, 200.0);
    assert_eq!(zone(10.0, 100.0), PaneDrop::Edge(SplitSide::Left));
    assert_eq!(zone(390.0, 100.0), PaneDrop::Edge(SplitSide::Right));
    assert_eq!(zone(200.0, 10.0), PaneDrop::Edge(SplitSide::Up));
    assert_eq!(zone(200.0, 190.0), PaneDrop::Edge(SplitSide::Down));
    assert_eq!(zone(200.0, 100.0), PaneDrop::Center);
    // Bands are 25% of the pane's width / height.
    assert_eq!(zone(99.0, 100.0), PaneDrop::Edge(SplitSide::Left));
    assert_eq!(zone(101.0, 100.0), PaneDrop::Center);
    // A corner goes to the edge nearest relative to the pane's size.
    assert_eq!(zone(5.0, 5.0), PaneDrop::Edge(SplitSide::Left));
    assert_eq!(zone(30.0, 2.0), PaneDrop::Edge(SplitSide::Up));
    // A degenerate pane never panics.
    assert_eq!(pane_drop_zone(0.0, 0.0, 0.0, 0.0), PaneDrop::Center);
}

/// Final review: a drop target recorded for one pane (e.g. from a tab scrolled out of view
/// under the pointer) must not apply when the drop lands on another pane.
#[test]
fn a_drop_only_applies_to_the_pane_it_landed_on() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let c = wt.open_tab(table("c"));
    let left = wt.group_of(a).unwrap();
    wt.split_tab(c, left, SplitSide::Right);
    let right = wt.group_of(c).unwrap();
    let before = wt.clone();
    assert!(!wt.drop_tab(c, DropTarget::Strip(left, 0), right));
    assert_eq!(wt, before);

    // Landing on the pane the target names applies it; the index counts the dragged tab.
    assert!(wt.drop_tab(c, DropTarget::Strip(left, 1), left));
    assert_eq!(group_tabs(&wt), vec![vec![a, c, b]]);
    assert!(wt.drop_tab(a, DropTarget::Strip(left, 3), left));
    assert_eq!(group_tabs(&wt), vec![vec![c, b, a]]);
    assert_layout_valid(&wt);
}

#[test]
fn pane_drops_split_at_an_edge_or_join_at_the_center() {
    let mut wt = WorktreeState::default();
    let a = wt.open_tab(table("a"));
    let b = wt.open_tab(table("b"));
    let g = wt.group_of(a).unwrap();
    assert!(wt.drop_tab(b, DropTarget::Pane(g, PaneDrop::Edge(SplitSide::Down)), g));
    assert_eq!(group_tabs(&wt), vec![vec![a], vec![b]]);
    let bottom = wt.group_of(b).unwrap();
    assert!(wt.drop_tab(a, DropTarget::Pane(bottom, PaneDrop::Center), bottom));
    assert_eq!(group_tabs(&wt), vec![vec![b, a]]);
    assert_layout_valid(&wt);
}

/// Final review: repeated splits beside the same pane must keep every pane resizable.
#[test]
fn repeated_splits_never_shrink_a_pane_below_the_minimum() {
    let mut wt = WorktreeState::default();
    let first = wt.open_tab(table("t0"));
    let g = wt.group_of(first).unwrap();
    let tabs: Vec<TabId> = (1..6)
        .map(|i| wt.open_tab_in(g, table(&format!("t{i}"))))
        .collect();
    for tab in tabs.iter().rev() {
        wt.split_tab(*tab, g, SplitSide::Right);
    }
    let sizes = sizes_of(&wt.split_root);
    assert_eq!(sizes.len(), 6);
    assert!(
        sizes.iter().all(|s| *s >= MIN_PANE_RATIO - 1e-5),
        "{sizes:?}"
    );
    assert_layout_valid(&wt);
    // Every divider can still move.
    for i in 0..5 {
        let before = sizes_of(&wt.split_root);
        let offset: f32 = before[..i].iter().sum();
        assert!(wt.set_divider(&[], i, offset + before[i] + 0.02));
        assert_ne!(sizes_of(&wt.split_root), before, "divider {i} is stuck");
    }
}

#[test]
fn open_new_table_and_replace_tab_with_table_preserves_id_group_and_position() {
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

    let left = wt.group_of(users).unwrap();
    assert!(wt.split_tab(orders, left, SplitSide::Right));
    wt.activate_tab(new_tbl);
    assert_eq!(
        group_tabs(&wt),
        vec![vec![users, new_tbl, logs], vec![orders]]
    );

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
        group_tabs(&wt),
        vec![vec![users, new_tbl, logs], vec![orders]]
    );
    assert_eq!(wt.group_of(new_tbl), Some(left));
    assert_eq!(wt.active_tab, Some(new_tbl));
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

    let left = wt.group_of(t1).unwrap();
    assert!(wt.split_tab(t2, left, SplitSide::Right));
    wt.activate_tab(t2);

    let closed = wt.close_object_tabs("public.orders");
    assert_eq!(closed, vec![t1, t2, t3]);
    let remaining: Vec<TabId> = wt.tabs.iter().map(|t| t.id).collect();
    assert_eq!(remaining, vec![users, archive]);
    assert!(wt.active_tab.is_some());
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
    assert_eq!(wt.active_tab, Some(public_id));

    let users = wt.open_object("users".into());
    assert_eq!(wt.active_tab, Some(users));

    assert_eq!(wt.open_er_diagram(Some("public".into())), public_id);
    assert_eq!(wt.tabs.len(), 2);
    assert_eq!(wt.active_tab, Some(public_id));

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
    assert_eq!(wt.active_tab, Some(compare_id));

    let users = wt.open_object("users".into());
    assert_eq!(wt.active_tab, Some(users));

    assert_eq!(wt.open_compare_sync(), compare_id);
    assert_eq!(wt.tabs.len(), 2);
    assert_eq!(wt.active_tab, Some(compare_id));
    assert_layout_valid(&wt);

    assert_eq!(wt.close_tab(compare_id), None);
    assert_eq!(wt.tabs.len(), 1);
    assert_eq!(wt.active_tab, Some(users));
    assert!(!wt.tabs.iter().any(|t| t.kind == TabKind::CompareSync));
    assert_layout_valid(&wt);

    let reopened_id = wt.open_compare_sync();
    assert_ne!(reopened_id, compare_id);
    assert_eq!(wt.tabs.len(), 2);
    assert_eq!(wt.active_tab, Some(reopened_id));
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
    assert_eq!(wt.active_tab, Some(first));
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
fn right_dock_arrival_auto_opens_and_allows_manual_dismiss() {
    let mut dock = RightDockState::default();
    assert!(!dock.open);
    assert_eq!(dock.tab, RightDockTab::Inspector);

    dock.toggle();
    assert!(dock.open);
    assert_eq!(dock.tab, RightDockTab::Inspector);

    dock.toggle_tab(RightDockTab::Inspector);
    assert!(!dock.open);

    dock.toggle_tab(RightDockTab::Approvals);
    assert!(dock.open);
    assert_eq!(dock.tab, RightDockTab::Approvals);

    dock.open_tab(RightDockTab::Inspector);
    assert!(dock.open);
    assert_eq!(dock.tab, RightDockTab::Inspector);

    dock.close();
    assert!(!dock.open);

    dock.on_undocked_approval_arrived();
    assert!(dock.open);
    assert_eq!(dock.tab, RightDockTab::Approvals);

    dock.close();
    assert!(!dock.open);

    dock.on_undocked_approval_arrived();
    assert!(dock.open);
    assert_eq!(dock.tab, RightDockTab::Approvals);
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
