use manta_app::layout::{
    Direction, DropAnchor, DropTarget, LayoutId, Layouts, MIN_PANE_RATIO, PaneDrop, SplitAxis,
    SplitNode, SplitSide, pane_drop_zone,
};
use manta_app::state::TabId;

fn t(n: u64) -> TabId {
    TabId(n)
}

fn check_node(node: &SplitNode, root: bool) {
    if let SplitNode::Split {
        sizes, children, ..
    } = node
    {
        assert_eq!(sizes.len(), children.len());
        if !root {
            assert!(children.len() >= 2, "non-root split with <2 children");
        }
        let sum: f32 = sizes.iter().sum();
        assert!((sum - 1.0).abs() < 1e-4, "sizes sum {sum}");
        children.iter().for_each(|c| check_node(c, false));
    }
}

fn assert_valid(l: &Layouts) {
    let mut seen = Vec::new();
    for tab in l.tabs() {
        let panes = l.panes(tab.id);
        assert!(!panes.is_empty(), "empty layout");
        assert!(panes.contains(&tab.focused), "focused not in layout");
        for p in panes {
            assert!(!seen.contains(&p), "{p:?} placed twice");
            seen.push(p);
        }
        check_node(&tab.root, true);
    }
    assert_eq!(l.active().is_some(), !l.tabs().is_empty());
    if let Some(a) = l.active() {
        assert!(l.get(a).is_some());
    }
}

fn sizes(l: &Layouts, id: LayoutId) -> Vec<f32> {
    match &l.get(id).unwrap().root {
        SplitNode::Split { sizes, .. } => sizes.clone(),
        SplitNode::Leaf(_) => vec![],
    }
}

fn close(a: &[f32], b: &[f32]) {
    assert_eq!(a.len(), b.len(), "{a:?} vs {b:?}");
    for (x, y) in a.iter().zip(b) {
        assert!((x - y).abs() < 1e-4, "{a:?} vs {b:?}");
    }
}

/// One layout holding `n` panes (ids 1..=n) split to the right in order.
fn row(n: u64) -> (Layouts, LayoutId) {
    let mut l = Layouts::default();
    let id = l.push(t(1), true);
    for i in 2..=n {
        assert!(l.insert_beside(t(i - 1), t(i), SplitSide::Right));
        assert_valid(&l);
    }
    (l, id)
}

#[test]
fn push_appends_and_activates_only_when_asked() {
    let mut l = Layouts::default();
    assert_eq!(l.active(), None);
    let a = l.push(t(1), false);
    assert_eq!(l.active(), Some(a), "first layout is active");
    let b = l.push(t(2), false);
    assert_eq!(l.active(), Some(a));
    let c = l.push(t(3), true);
    assert_eq!(l.active(), Some(c));
    assert_eq!(l.focused(), Some(t(3)));
    let ids: Vec<_> = l.tabs().iter().map(|x| x.id).collect();
    assert_eq!(ids, vec![a, b, c]);
    assert_valid(&l);
}

#[test]
fn insert_beside_right_halves_the_target_share() {
    let (mut l, id) = row(2);
    close(&sizes(&l, id), &[0.5, 0.5]);
    assert_eq!(l.panes(id), vec![t(1), t(2)]);
    assert!(l.insert_beside(t(2), t(3), SplitSide::Right));
    assert_valid(&l);
    close(&sizes(&l, id), &[0.5, 0.25, 0.25]);
    assert_eq!(l.focused(), Some(t(1)), "focus unchanged");
    assert!(!l.insert_beside(t(99), t(4), SplitSide::Right));
    assert!(
        !l.insert_beside(t(1), t(3), SplitSide::Right),
        "already placed"
    );
}

#[test]
fn insert_beside_down_nests_a_vertical_split() {
    let (mut l, id) = row(2);
    assert!(l.insert_beside(t(2), t(3), SplitSide::Down));
    assert_valid(&l);
    let SplitNode::Split { children, .. } = &l.get(id).unwrap().root else {
        panic!()
    };
    assert!(matches!(
        &children[1],
        SplitNode::Split { axis: SplitAxis::Vertical, children, .. } if children.len() == 2
    ));
    assert_eq!(l.panes(id), vec![t(1), t(2), t(3)]);
}

#[test]
fn insert_beside_left_and_up_insert_before() {
    let mut l = Layouts::default();
    let id = l.push(t(1), true);
    assert!(l.insert_beside(t(1), t(2), SplitSide::Left));
    assert_eq!(l.panes(id), vec![t(2), t(1)]);
    assert!(l.insert_beside(t(1), t(3), SplitSide::Up));
    assert_eq!(l.panes(id), vec![t(2), t(3), t(1)]);
    assert_valid(&l);
}

#[test]
fn repeated_inserts_never_shrink_below_min_ratio() {
    // One split: shares even out at 1/n, which stays above the minimum up to 9 panes.
    let mut l = Layouts::default();
    let id = l.push(t(1), true);
    for i in 2..=9 {
        assert!(l.insert_beside(t(1), t(i), SplitSide::Right));
        assert_valid(&l);
        assert!(sizes(&l, id).iter().all(|s| *s > MIN_PANE_RATIO));
    }
    // Spiral of nested splits: 12 inserts, every split stays above the minimum.
    let mut l = Layouts::default();
    l.push(t(1), true);
    for i in 2..=13 {
        let side = if i % 2 == 0 {
            SplitSide::Right
        } else {
            SplitSide::Down
        };
        assert!(l.insert_beside(t(i - 1), t(i), side));
        assert_valid(&l);
    }
    fn min_share(n: &SplitNode) -> f32 {
        match n {
            SplitNode::Leaf(_) => 1.0,
            SplitNode::Split {
                sizes, children, ..
            } => children
                .iter()
                .map(min_share)
                .chain(sizes.iter().copied())
                .fold(1.0, f32::min),
        }
    }
    assert!(min_share(&l.tabs()[0].root) > MIN_PANE_RATIO);
}

#[test]
fn remove_gives_share_to_previous_sibling_and_collapses() {
    let (mut l, id) = row(3);
    assert!(l.remove(t(2)));
    assert_valid(&l);
    close(&sizes(&l, id), &[0.75, 0.25]);
    assert!(l.remove(t(1)), "first child: share goes to the next");
    assert_valid(&l);
    assert!(
        matches!(l.get(id).unwrap().root, SplitNode::Leaf(p) if p == t(3)),
        "single-child split collapses"
    );
    assert!(!l.remove(t(99)));
}

#[test]
fn remove_focused_moves_focus_to_previous_pane_else_next() {
    let (mut l, _) = row(3);
    assert!(l.focus(t(2)));
    l.remove(t(2));
    assert_valid(&l);
    assert_eq!(l.focused(), Some(t(1)));
    assert!(l.focus(t(1)));
    l.remove(t(1));
    assert_valid(&l);
    assert_eq!(l.focused(), Some(t(3)));
}

#[test]
fn remove_last_pane_removes_layout_and_activates_previous_else_next() {
    let mut l = Layouts::default();
    let a = l.push(t(1), true);
    let b = l.push(t(2), true);
    let c = l.push(t(3), true);
    assert_eq!(l.active(), Some(c));
    l.remove(t(3));
    assert_valid(&l);
    assert_eq!(l.active(), Some(b), "previous becomes active");
    assert!(l.activate(a));
    l.remove(t(1));
    assert_valid(&l);
    assert_eq!(l.active(), Some(b), "else the next");
    l.remove(t(2));
    assert_valid(&l);
    assert!(l.tabs().is_empty());
    assert_eq!(l.focused(), None);
    assert!(l.shown().is_empty());
}

#[test]
fn remove_in_inactive_layout_keeps_active_and_focus() {
    let mut l = Layouts::default();
    let a = l.push(t(1), true);
    l.push(t(2), false);
    l.insert_beside(t(2), t(3), SplitSide::Right);
    l.remove(t(3));
    l.remove(t(2));
    assert_valid(&l);
    assert_eq!(l.active(), Some(a));
    assert_eq!(l.focused(), Some(t(1)));
    assert_eq!(l.tabs().len(), 1);
}

#[test]
fn move_beside_across_layouts_removes_emptied_source() {
    let mut l = Layouts::default();
    let a = l.push(t(1), true);
    l.push(t(2), false);
    assert!(l.move_beside(t(2), t(1), SplitSide::Left));
    assert_valid(&l);
    assert_eq!(l.tabs().len(), 1);
    assert_eq!(l.panes(a), vec![t(2), t(1)]);
    assert_eq!(l.focused(), Some(t(2)));
    assert_eq!(l.active(), Some(a));
}

#[test]
fn move_beside_onto_itself_or_unknown_is_a_noop() {
    let (mut l, _) = row(2);
    let before = l.clone();
    assert!(!l.move_beside(t(1), t(1), SplitSide::Right));
    assert!(!l.move_beside(t(1), t(99), SplitSide::Right));
    assert!(!l.move_beside(t(99), t(1), SplitSide::Right));
    assert_eq!(l, before);
}

#[test]
fn move_to_layout_splits_right_of_its_focused_pane() {
    let mut l = Layouts::default();
    let a = l.push(t(1), true);
    l.insert_beside(t(1), t(2), SplitSide::Right);
    l.focus(t(1));
    let b = l.push(t(3), false);
    assert!(l.move_to_layout(t(3), a));
    assert_valid(&l);
    assert_eq!(l.panes(a), vec![t(1), t(3), t(2)]);
    assert!(l.get(b).is_none());
    assert_eq!(l.focused(), Some(t(3)));
}

#[test]
fn move_to_layout_within_same_layout_is_a_noop() {
    let (mut l, id) = row(2);
    let before = l.clone();
    assert!(!l.move_to_layout(t(2), id));
    assert!(!l.move_to_layout(t(2), LayoutId(999)));
    assert_eq!(l, before);
}

#[test]
fn move_to_new_layout_clamps_index_and_reorders_a_lone_pane() {
    let (mut l, a) = row(2);
    let b = l.push(t(3), false);
    assert!(l.move_to_new_layout(t(2), 99));
    assert_valid(&l);
    assert_eq!(l.tabs().len(), 3);
    let last = l.tabs()[2].id;
    assert_eq!(l.panes(last), vec![t(2)]);
    assert_eq!(l.active(), Some(last));
    assert_eq!(l.panes(a), vec![t(1)]);
    // Lone pane: reorder instead of creating a layout.
    assert!(l.move_to_new_layout(t(2), 0));
    assert_valid(&l);
    assert_eq!(l.tabs().len(), 3);
    assert_eq!(l.tabs()[0].id, last);
    assert_eq!(l.tabs()[1].id, a);
    assert_eq!(l.tabs()[2].id, b);
    assert_eq!(l.focused(), Some(t(2)));
    assert!(!l.move_to_new_layout(t(99), 0));
}

#[test]
fn reorder_clamps_and_keeps_active() {
    let mut l = Layouts::default();
    let a = l.push(t(1), true);
    let b = l.push(t(2), false);
    let c = l.push(t(3), false);
    assert!(l.reorder(a, 99));
    assert_valid(&l);
    let ids: Vec<_> = l.tabs().iter().map(|x| x.id).collect();
    assert_eq!(ids, vec![b, c, a]);
    assert_eq!(l.active(), Some(a));
    assert!(l.reorder(c, 0));
    assert_eq!(l.tabs()[0].id, c);
    assert!(!l.reorder(LayoutId(999), 0));
}

/// Ported from worktree_state.rs: dragging a divider to the extreme clamps.
#[test]
fn set_divider_moves_only_neighbours_and_clamps() {
    let (mut l, id) = row(3);
    close(&sizes(&l, id), &[0.5, 0.25, 0.25]);
    assert!(l.set_divider(id, &[], 0, 0.6));
    close(&sizes(&l, id), &[0.6, 0.15, 0.25]);
    assert!(l.set_divider(id, &[], 0, 0.74));
    close(&sizes(&l, id), &[0.65, 0.1, 0.25]);
    assert!(l.set_divider(id, &[], 0, -1.0));
    close(&sizes(&l, id), &[0.1, 0.65, 0.25]);
    assert_valid(&l);
    let before = l.clone();
    assert!(!l.set_divider(id, &[0], 0, 0.3), "path into a leaf");
    assert!(
        !l.set_divider(id, &[], 2, 0.3),
        "no divider after the last child"
    );
    assert!(!l.set_divider(LayoutId(999), &[], 0, 0.3));
    assert_eq!(l, before);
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

#[test]
fn drop_target_anchor_maps_panes_and_tab_row() {
    assert_eq!(
        DropTarget::Pane(t(7), PaneDrop::Center).anchor(),
        DropAnchor::Pane(t(7))
    );
    assert_eq!(
        DropTarget::Pane(t(7), PaneDrop::Edge(SplitSide::Up)).anchor(),
        DropAnchor::Pane(t(7))
    );
    assert_eq!(DropTarget::Layout(LayoutId(1)).anchor(), DropAnchor::TabRow);
    assert_eq!(DropTarget::NewLayout(2).anchor(), DropAnchor::TabRow);
}

/// Layouts of one pane each (ids 1..=n), the first active.
fn tabs(n: u64) -> (Layouts, Vec<LayoutId>) {
    let mut l = Layouts::default();
    let ids = (1..=n).map(|i| l.push(t(i), false)).collect();
    (l, ids)
}

#[test]
fn rename_trims_and_empty_unnames() {
    let (mut l, ids) = tabs(1);
    assert!(l.rename(ids[0], Some("  x ".into())));
    assert_eq!(l.get(ids[0]).unwrap().name.as_deref(), Some("x"));
    l.rename(ids[0], Some("".into()));
    assert_eq!(l.get(ids[0]).unwrap().name, None);
}

#[test]
fn close_focused_returns_to_previous_focus() {
    let (mut l, id) = row(3);
    l.focus(t(1));
    l.focus(t(3));
    l.focus(t(2));
    l.remove(t(2));
    assert_eq!(l.get(id).unwrap().focused, t(3));
    assert_valid(&l);
}

#[test]
fn closing_zoomed_pane_ends_zoom() {
    let (mut l, id) = row(2);
    assert!(l.toggle_zoom(t(2)));
    l.remove(t(2));
    let tab = l.get(id).unwrap();
    assert_eq!(tab.zoomed, None);
    assert_eq!(tab.focused, t(1));
}

#[test]
fn one_pane_layout_does_not_zoom() {
    let (mut l, ids) = tabs(1);
    assert!(!l.toggle_zoom(t(1)));
    assert_eq!(l.get(ids[0]).unwrap().zoomed, None);
}

#[test]
fn focus_while_zoomed_moves_zoom() {
    let (mut l, id) = row(2);
    l.toggle_zoom(t(1));
    assert_eq!(l.visible_root(id), Some(&SplitNode::Leaf(t(1))));
    l.focus(t(2));
    assert_eq!(l.get(id).unwrap().zoomed, Some(t(2)));
}

#[test]
fn split_ends_zoom() {
    let (mut l, id) = row(2);
    l.toggle_zoom(t(1));
    assert!(l.insert_beside(t(1), t(3), SplitSide::Right));
    assert_eq!(l.get(id).unwrap().zoomed, None);
}

#[test]
fn settle_active_hands_over_to_next_shown() {
    let (mut l, ids) = tabs(3);
    l.activate(ids[1]);
    assert!(l.settle(ids[1], 5));
    assert_eq!(l.active(), Some(ids[2]));
    assert_eq!(l.shown_tabs(), vec![ids[0], ids[2]]);
}

#[test]
fn settle_all_leaves_no_active() {
    let (mut l, ids) = tabs(2);
    ids.iter().for_each(|id| {
        l.settle(*id, 1);
    });
    assert_eq!(l.active(), None);
    assert!(l.shown_tabs().is_empty());
}

#[test]
fn activate_unsettles() {
    let (mut l, ids) = tabs(2);
    l.settle(ids[0], 1);
    assert!(l.activate(ids[0]));
    assert_eq!(l.get(ids[0]).unwrap().settled, None);
    assert_eq!(l.active(), Some(ids[0]));
}

#[test]
fn step_skips_settled_and_wraps() {
    let (mut l, ids) = tabs(3);
    l.settle(ids[1], 1);
    l.activate(ids[2]);
    assert!(l.step(1));
    assert_eq!(l.active(), Some(ids[0]));
    assert!(l.step(-1));
    assert_eq!(l.active(), Some(ids[2]));
}

#[test]
fn nth_shown_ignores_settled() {
    let (mut l, ids) = tabs(2);
    l.settle(ids[0], 1);
    assert_eq!(l.nth_shown(0), Some(ids[1]));
}

#[test]
fn neighbour_picks_adjacent_with_most_overlap() {
    // row[a, col[b, c]]
    let (mut l, _) = row(1);
    l.insert_beside(t(1), t(2), SplitSide::Right);
    l.insert_beside(t(2), t(3), SplitSide::Down);
    assert_eq!(l.neighbour(t(1), Direction::Right), Some(t(2)));
    assert_eq!(l.neighbour(t(3), Direction::Left), Some(t(1)));
    assert_eq!(l.neighbour(t(2), Direction::Down), Some(t(3)));
    assert_eq!(l.neighbour(t(1), Direction::Left), None);
}

#[test]
fn swap_exchanges_leaves_and_keeps_focus_on_moved_pane() {
    let (mut l, id) = row(2);
    assert!(l.swap(t(1), t(2)));
    assert_eq!(l.panes(id), vec![t(2), t(1)]);
    assert_eq!(l.get(id).unwrap().focused, t(1));
}

#[test]
fn removing_active_layout_skips_settled_tabs() {
    let (mut l, ids) = tabs(3);
    l.settle(ids[0], 1);
    l.activate(ids[2]);
    l.remove(t(3));
    assert_eq!(l.active(), Some(ids[1]));
    l.settle(ids[1], 2);
    l.remove(t(2));
    assert_eq!(l.active(), None);
    assert!(l.get(ids[0]).unwrap().settled.is_some());
}

#[test]
fn unsettle_restores_active_when_none() {
    let (mut l, ids) = tabs(1);
    l.settle(ids[0], 1);
    assert_eq!(l.active(), None);
    assert!(l.unsettle(ids[0]));
    assert_eq!(l.active(), Some(ids[0]));
}

#[test]
fn unsettle_keeps_existing_active() {
    let (mut l, ids) = tabs(2);
    l.activate(ids[0]);
    l.settle(ids[1], 1);
    assert!(l.unsettle(ids[1]));
    assert_eq!(l.active(), Some(ids[0]));
}

#[test]
fn is_consistent_accepts_exactly_its_panes() {
    let (l, _) = row(2);
    assert!(l.is_consistent(&[t(1), t(2)].into()));
}

#[test]
fn is_consistent_rejects_a_pane_outside_the_tab_set() {
    let (l, _) = row(2);
    assert!(!l.is_consistent(&[t(1)].into()));
}

#[test]
fn is_consistent_rejects_a_tab_in_no_layout() {
    let (l, _) = row(2);
    assert!(!l.is_consistent(&[t(1), t(2), t(3)].into()));
}

#[test]
fn is_consistent_rejects_a_layout_id_past_next_id() {
    let (l, _) = row(1);
    let mut v = serde_json::to_value(&l).unwrap();
    v["next_id"] = 0.into();
    let l: Layouts = serde_json::from_value(v).unwrap();
    assert!(!l.is_consistent(&[t(1)].into()));
}
