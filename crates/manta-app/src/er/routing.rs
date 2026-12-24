//! GPUI-free column-to-column edge routing, Crow's Foot geometry, and hit-testing.

use std::collections::HashMap;

use crate::er::layout::{CardRect, ErLayout};
use crate::er::model::{Cardinality, DetailLevel, ErGraph, ErTable};
use crate::er::{HEADER_H, ROW_H};

const SIDE_CLEARANCE: f32 = 24.0;
const STUB_LEN: f32 = 14.0;
const PARALLEL_HANDLE_STEP: f32 = 14.0;
const PARALLEL_STUB_STEP: f32 = 8.0;
const C_CURVE_OFFSET: f32 = 44.0;
const HIT_SAMPLES: usize = 16;

const TICK_HALF_H: f32 = 5.5;
const CIRCLE_RADIUS: f32 = 3.5;
const CROW_LEN: f32 = 11.0;
const CROW_SPREAD_Y: f32 = 5.5;

/// 2D point in logical world coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

impl Pt {
    /// Creates a new point at `(x, y)`.
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Which vertical edge of a table card an edge attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeSide {
    Left,
    Right,
}

/// Vector path primitive shared between GPUI canvas rendering and SVG export.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathSegment {
    Line(Pt, Pt),
    Cubic(Pt, Pt, Pt, Pt),
}

/// Circular Crow's Foot cardinality marker (`0..1` / `0..N`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CircleMarker {
    pub center: Pt,
    pub radius: f32,
}

/// Complete routed geometry for a single foreign-key relationship.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutedEdge {
    pub relation_id: String,
    pub child_table: String,
    pub parent_table: String,
    pub child_side: EdgeSide,
    pub parent_side: EdgeSide,
    pub segments: Vec<PathSegment>,
    pub circles: Vec<CircleMarker>,
    pub hit_polyline: Vec<Pt>,
    /// Axis-aligned world-space bounding box `(min_x, min_y, max_x, max_y)` enclosing
    /// all segments (including Bezier control points) and circle markers.
    pub bounds: (f32, f32, f32, f32),
}

/// Returns true when two `(min_x, min_y, max_x, max_y)` rectangles intersect.
pub fn bounds_intersect(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
    a.0 <= b.2 && a.2 >= b.0 && a.1 <= b.3 && a.3 >= b.1
}

/// Evaluates a cubic Bezier curve `(p0, c1, c2, p3)` at parameter `t` in `[0.0, 1.0]`.
pub fn eval_cubic(p0: Pt, c1: Pt, c2: Pt, p3: Pt, t: f32) -> Pt {
    let u = 1.0 - t;
    let uu = u * u;
    let tt = t * t;
    let uuu = uu * u;
    let ttt = tt * t;
    let b1 = 3.0 * uu * t;
    let b2 = 3.0 * u * tt;
    Pt {
        x: uuu * p0.x + b1 * c1.x + b2 * c2.x + ttt * p3.x,
        y: uuu * p0.y + b1 * c1.y + b2 * c2.y + ttt * p3.y,
    }
}

/// Computes Crow's Foot marker segments and circles anchored at `anchor`
/// extending in `outward_dir_x` (`-1.0` for Left, `+1.0` for Right).
pub fn crows_foot_geometry(
    anchor: Pt,
    outward_dir_x: f32,
    cardinality: Cardinality,
) -> (Vec<PathSegment>, Vec<CircleMarker>) {
    let dir = if outward_dir_x >= 0.0 { 1.0 } else { -1.0 };
    let mut segments = Vec::new();
    let mut circles = Vec::new();

    let push_tick = |segs: &mut Vec<PathSegment>, offset: f32| {
        let x = anchor.x + dir * offset;
        segs.push(PathSegment::Line(
            Pt::new(x, anchor.y - TICK_HALF_H),
            Pt::new(x, anchor.y + TICK_HALF_H),
        ));
    };

    let push_crow = |segs: &mut Vec<PathSegment>| {
        let vx = anchor.x + dir * CROW_LEN;
        let vertex = Pt::new(vx, anchor.y);
        segs.push(PathSegment::Line(
            vertex,
            Pt::new(anchor.x, anchor.y - CROW_SPREAD_Y),
        ));
        segs.push(PathSegment::Line(vertex, Pt::new(anchor.x, anchor.y)));
        segs.push(PathSegment::Line(
            vertex,
            Pt::new(anchor.x, anchor.y + CROW_SPREAD_Y),
        ));
    };

    match cardinality {
        Cardinality::One => {
            push_tick(&mut segments, 5.0);
            push_tick(&mut segments, 10.0);
        }
        Cardinality::ZeroOrOne => {
            push_tick(&mut segments, 5.0);
            circles.push(CircleMarker {
                center: Pt::new(anchor.x + dir * 12.5, anchor.y),
                radius: CIRCLE_RADIUS,
            });
        }
        Cardinality::ZeroOrMany => {
            push_crow(&mut segments);
            circles.push(CircleMarker {
                center: Pt::new(anchor.x + dir * (CROW_LEN + CIRCLE_RADIUS + 1.0), anchor.y),
                radius: CIRCLE_RADIUS,
            });
        }
        Cardinality::OneOrMany => {
            push_crow(&mut segments);
            push_tick(&mut segments, CROW_LEN + 3.0);
        }
    }

    (segments, circles)
}

/// Routes all visible relations in `graph` whose both endpoints exist in `layout.cards`.
pub fn route_edges(graph: &ErGraph, layout: &ErLayout, detail: DetailLevel) -> Vec<RoutedEdge> {
    let mut out = Vec::new();
    let mut pair_counts: HashMap<(&str, &str), usize> = HashMap::new();

    for rel in &graph.relations {
        let (Some(child_card), Some(parent_card)) = (
            layout.card(&rel.child_table),
            layout.card(&rel.parent_table),
        ) else {
            continue;
        };
        let (Some(child_table), Some(parent_table)) = (
            graph.table(&rel.child_table),
            graph.table(&rel.parent_table),
        ) else {
            continue;
        };

        let pair_key = unordered_pair(&rel.child_table, &rel.parent_table);
        let parallel_idx = *pair_counts
            .entry(pair_key)
            .and_modify(|c| *c += 1)
            .or_insert(0);

        out.push(route_single_relation(
            rel,
            child_table,
            parent_table,
            child_card,
            parent_card,
            detail,
            parallel_idx,
        ));
    }

    out
}

/// Re-routes in place only the edges touching `table_id` (used during live card drag to
/// avoid O(all relations) re-routing on every pointer move).
pub fn update_edges_for_table(
    edges: &mut [RoutedEdge],
    graph: &ErGraph,
    layout: &ErLayout,
    detail: DetailLevel,
    table_id: &str,
) {
    let mut pair_counts: HashMap<(&str, &str), usize> = HashMap::new();
    let mut updated: HashMap<&str, RoutedEdge> = HashMap::new();

    for rel in &graph.relations {
        if rel.child_table != table_id && rel.parent_table != table_id {
            continue;
        }
        let (Some(child_card), Some(parent_card)) = (
            layout.card(&rel.child_table),
            layout.card(&rel.parent_table),
        ) else {
            continue;
        };
        let (Some(child_table), Some(parent_table)) = (
            graph.table(&rel.child_table),
            graph.table(&rel.parent_table),
        ) else {
            continue;
        };

        let pair_key = unordered_pair(&rel.child_table, &rel.parent_table);
        let parallel_idx = *pair_counts
            .entry(pair_key)
            .and_modify(|c| *c += 1)
            .or_insert(0);

        updated.insert(
            rel.id.as_str(),
            route_single_relation(
                rel,
                child_table,
                parent_table,
                child_card,
                parent_card,
                detail,
                parallel_idx,
            ),
        );
    }

    if updated.is_empty() {
        return;
    }

    for edge in edges.iter_mut() {
        if let Some(replacement) = updated.remove(edge.relation_id.as_str()) {
            *edge = replacement;
        }
    }
}

fn unordered_pair<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    if a <= b { (a, b) } else { (b, a) }
}

fn route_single_relation(
    rel: &crate::er::model::ErRelation,
    child_table: &ErTable,
    parent_table: &ErTable,
    child_card: &CardRect,
    parent_card: &CardRect,
    detail: DetailLevel,
    parallel_idx: usize,
) -> RoutedEdge {
    let stagger = parallel_idx as f32 * PARALLEL_HANDLE_STEP;
    let is_self_ref = rel.is_self_ref || rel.child_table == rel.parent_table;
    let (child_side, parent_side) = choose_sides(child_card, parent_card, is_self_ref);
    let child_dir = side_dir(child_side);
    let parent_dir = side_dir(parent_side);

    let child_ys = resolve_column_ys(child_table, child_card, &rel.child_columns, detail);
    let parent_ys = resolve_column_ys(parent_table, parent_card, &rel.parent_columns, detail);

    let mut segments = Vec::new();
    let stub_len = STUB_LEN + parallel_idx as f32 * PARALLEL_STUB_STEP;

    let is_composite = child_ys.len() > 1 || parent_ys.len() > 1;
    let child_anchor = if is_composite {
        emit_collector(
            side_x(child_card, child_side),
            child_dir,
            stub_len,
            &child_ys,
            &mut segments,
        )
    } else {
        Pt::new(side_x(child_card, child_side), child_ys[0])
    };

    let parent_anchor = if is_composite {
        emit_collector(
            side_x(parent_card, parent_side),
            parent_dir,
            stub_len,
            &parent_ys,
            &mut segments,
        )
    } else {
        Pt::new(side_x(parent_card, parent_side), parent_ys[0])
    };

    let (c1, c2) = compute_control_points(
        child_anchor,
        parent_anchor,
        child_card,
        parent_card,
        child_side,
        parent_side,
        is_self_ref,
        stagger,
    );

    segments.push(PathSegment::Cubic(child_anchor, c1, c2, parent_anchor));

    let hit_polyline: Vec<Pt> = (0..=HIT_SAMPLES)
        .map(|i| {
            eval_cubic(
                child_anchor,
                c1,
                c2,
                parent_anchor,
                i as f32 / HIT_SAMPLES as f32,
            )
        })
        .collect();

    let (child_marker_segs, child_circles) =
        crows_foot_geometry(child_anchor, child_dir, rel.child_cardinality);
    let (parent_marker_segs, parent_circles) =
        crows_foot_geometry(parent_anchor, parent_dir, rel.parent_cardinality);

    segments.extend(child_marker_segs);
    segments.extend(parent_marker_segs);

    let mut circles = Vec::with_capacity(child_circles.len() + parent_circles.len());
    circles.extend(child_circles);
    circles.extend(parent_circles);

    let bounds = compute_edge_bounds(&segments, &circles);

    RoutedEdge {
        relation_id: rel.id.clone(),
        child_table: rel.child_table.clone(),
        parent_table: rel.parent_table.clone(),
        child_side,
        parent_side,
        segments,
        circles,
        hit_polyline,
        bounds,
    }
}

fn compute_edge_bounds(segments: &[PathSegment], circles: &[CircleMarker]) -> (f32, f32, f32, f32) {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    let mut include = |p: Pt| {
        if p.x.is_finite() && p.y.is_finite() {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
    };

    for seg in segments {
        match *seg {
            PathSegment::Line(a, b) => {
                include(a);
                include(b);
            }
            PathSegment::Cubic(p0, c1, c2, p3) => {
                include(p0);
                include(c1);
                include(c2);
                include(p3);
            }
        }
    }

    for c in circles {
        if c.center.x.is_finite() && c.center.y.is_finite() && c.radius.is_finite() {
            let r = c.radius.abs();
            min_x = min_x.min(c.center.x - r);
            min_y = min_y.min(c.center.y - r);
            max_x = max_x.max(c.center.x + r);
            max_y = max_y.max(c.center.y + r);
        }
    }

    if min_x.is_finite() {
        (min_x, min_y, max_x, max_y)
    } else {
        (0.0, 0.0, 0.0, 0.0)
    }
}

/// Returns the `relation_id` of the closest routed edge within `tolerance` world px of `world_pt`.
pub fn hit_test_edge(edges: &[RoutedEdge], world_pt: Pt, tolerance: f32) -> Option<String> {
    if !world_pt.x.is_finite()
        || !world_pt.y.is_finite()
        || !tolerance.is_finite()
        || tolerance < 0.0
    {
        return None;
    }

    let tol_sq = tolerance * tolerance;
    let query_box = (
        world_pt.x - tolerance,
        world_pt.y - tolerance,
        world_pt.x + tolerance,
        world_pt.y + tolerance,
    );
    let mut best: Option<(f32, &str)> = None;

    for edge in edges {
        if !bounds_intersect(edge.bounds, query_box) {
            continue;
        }
        for pair in edge.hit_polyline.windows(2) {
            let dist_sq = point_to_segment_dist_sq(world_pt, pair[0], pair[1]);
            if dist_sq <= tol_sq && best.is_none_or(|(best_sq, _)| dist_sq < best_sq) {
                best = Some((dist_sq, edge.relation_id.as_str()));
            }
        }
    }

    best.map(|(_, id)| id.to_string())
}

fn choose_sides(
    child_card: &CardRect,
    parent_card: &CardRect,
    is_self_ref: bool,
) -> (EdgeSide, EdgeSide) {
    if is_self_ref {
        (EdgeSide::Right, EdgeSide::Right)
    } else if parent_card.right() + SIDE_CLEARANCE <= child_card.x {
        (EdgeSide::Left, EdgeSide::Right)
    } else if child_card.right() + SIDE_CLEARANCE <= parent_card.x {
        (EdgeSide::Right, EdgeSide::Left)
    } else {
        (EdgeSide::Right, EdgeSide::Right)
    }
}

fn side_x(card: &CardRect, side: EdgeSide) -> f32 {
    match side {
        EdgeSide::Left => card.x,
        EdgeSide::Right => card.right(),
    }
}

fn side_dir(side: EdgeSide) -> f32 {
    match side {
        EdgeSide::Left => -1.0,
        EdgeSide::Right => 1.0,
    }
}

fn resolve_column_ys(
    table: &ErTable,
    card: &CardRect,
    column_names: &[String],
    detail: DetailLevel,
) -> Vec<f32> {
    if column_names.is_empty() {
        return vec![card.center_y()];
    }

    let visible = table.visible_columns(detail);
    column_names
        .iter()
        .map(|name| {
            let pos = visible
                .iter()
                .position(|(_, c)| c.name == *name)
                .or_else(|| {
                    visible
                        .iter()
                        .position(|(_, c)| c.name.eq_ignore_ascii_case(name))
                });
            match pos {
                Some(idx) => card.y + HEADER_H + (idx as f32 + 0.5) * ROW_H,
                None => card.center_y(),
            }
        })
        .collect()
}

fn emit_collector(
    edge_x: f32,
    dir: f32,
    stub_len: f32,
    ys: &[f32],
    segments: &mut Vec<PathSegment>,
) -> Pt {
    if ys.len() <= 1 {
        return Pt::new(edge_x, ys.first().copied().unwrap_or(0.0));
    }
    let stub_x = edge_x + dir * stub_len;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &y in ys {
        min_y = min_y.min(y);
        max_y = max_y.max(y);
        segments.push(PathSegment::Line(Pt::new(edge_x, y), Pt::new(stub_x, y)));
    }
    segments.push(PathSegment::Line(
        Pt::new(stub_x, min_y),
        Pt::new(stub_x, max_y),
    ));
    Pt::new(stub_x, (min_y + max_y) * 0.5)
}

#[allow(clippy::too_many_arguments)]
fn compute_control_points(
    p0: Pt,
    p3: Pt,
    child_card: &CardRect,
    parent_card: &CardRect,
    child_side: EdgeSide,
    parent_side: EdgeSide,
    is_self_ref: bool,
    stagger: f32,
) -> (Pt, Pt) {
    if child_side == parent_side {
        let max_x =
            p0.x.max(p3.x)
                .max(child_card.right())
                .max(parent_card.right());
        let c_x = max_x + C_CURVE_OFFSET + stagger;
        if is_self_ref && (p0.y - p3.y).abs() < 1.0 {
            (Pt::new(c_x, p0.y - 16.0), Pt::new(c_x, p3.y + 16.0))
        } else {
            (Pt::new(c_x, p0.y), Pt::new(c_x, p3.y))
        }
    } else {
        let dx = (p3.x - p0.x).abs();
        let handle = (dx * 0.45).clamp(36.0, 160.0) + stagger;
        let c1 = Pt::new(p0.x + side_dir(child_side) * handle, p0.y);
        let c2 = Pt::new(p3.x + side_dir(parent_side) * handle, p3.y);
        (c1, c2)
    }
}

fn point_to_segment_dist_sq(p: Pt, a: Pt, b: Pt) -> f32 {
    let abx = b.x - a.x;
    let aby = b.y - a.y;
    let apx = p.x - a.x;
    let apy = p.y - a.y;
    let ab_len_sq = abx * abx + aby * aby;
    if ab_len_sq <= f32::EPSILON {
        return apx * apx + apy * apy;
    }
    let t = ((apx * abx + apy * aby) / ab_len_sq).clamp(0.0, 1.0);
    let cx = a.x + t * abx;
    let cy = a.y + t * aby;
    let dx = p.x - cx;
    let dy = p.y - cy;
    dx * dx + dy * dy
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::er::layout::{CardRect, ErLayout};
    use crate::er::model::{Cardinality, DetailLevel, build_er_graph};
    use crate::er::{HEADER_H, ROW_H};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, ForeignKeyInfo, IndexInfo, ObjectSchema};
    use std::collections::HashMap;

    fn col(name: &str, data_type: &str, nullable: bool, is_primary_key: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable,
            is_primary_key,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    fn unique_idx(name: &str, columns: &[&str]) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|s| (*s).into()).collect(),
            is_unique: true,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
            ..Default::default()
        }
    }

    fn fk(columns: &[&str], referenced_table: &str, referenced_columns: &[&str]) -> ForeignKeyInfo {
        ForeignKeyInfo {
            name: None,
            columns: columns.iter().map(|s| (*s).into()).collect(),
            referenced_table: referenced_table.into(),
            referenced_columns: referenced_columns.iter().map(|s| (*s).into()).collect(),
            referenced_database: None,
            on_delete: None,
            on_update: None,
        }
    }

    fn tbl(
        name: &str,
        columns: Vec<ColumnInfo>,
        indexes: Vec<IndexInfo>,
        foreign_keys: Vec<ForeignKeyInfo>,
    ) -> ObjectSchema {
        ObjectSchema {
            name: name.into(),
            schema: None,
            kind: "table".into(),
            columns,
            indexes,
            foreign_keys,
        }
    }

    fn make_layout(cards: Vec<CardRect>) -> ErLayout {
        let mut map = HashMap::new();
        for c in cards {
            map.insert(c.table_id.clone(), c);
        }
        let mut layout = ErLayout {
            cards: map,
            bounds: (0.0, 0.0),
        };
        layout.recompute_bounds();
        layout
    }

    #[test]
    fn single_fk_anchors_to_exact_column_row_y_in_all_and_keys_only() {
        let users = tbl(
            "users",
            vec![
                col("id", "integer", false, true),
                col("display_name", "text", false, false),
                col("email", "text", false, false),
                col("bio", "text", true, false),
            ],
            vec![unique_idx("ux_users_email", &["email"])],
            vec![],
        );
        let invites = tbl(
            "invites",
            vec![
                col("id", "integer", false, true),
                col("note", "text", true, false),
                col("target_email", "text", false, false),
            ],
            vec![],
            vec![fk(&["target_email"], "users", &["email"])],
        );

        let graph = build_er_graph(EngineKind::Sqlite, "main", &[users, invites], None);
        let users_card = CardRect {
            table_id: "users".into(),
            x: 40.0,
            y: 60.0,
            w: 220.0,
            h: 140.0,
        };
        let invites_card = CardRect {
            table_id: "invites".into(),
            x: 360.0,
            y: 120.0,
            w: 220.0,
            h: 120.0,
        };
        let layout = make_layout(vec![users_card.clone(), invites_card.clone()]);

        // AllColumns: users.email is visible index 2; invites.target_email is visible index 2.
        let edges_all = route_edges(&graph, &layout, DetailLevel::AllColumns);
        assert_eq!(edges_all.len(), 1);
        let trunk_all = edges_all[0]
            .segments
            .iter()
            .find_map(|seg| match *seg {
                PathSegment::Cubic(p0, _, _, p3) => Some((p0, p3)),
                _ => None,
            })
            .expect("expected cubic trunk");
        let expected_child_all_y = invites_card.y + HEADER_H + 2.5 * ROW_H;
        let expected_parent_all_y = users_card.y + HEADER_H + 2.5 * ROW_H;
        assert!((trunk_all.0.y - expected_child_all_y).abs() < 1e-3);
        assert!((trunk_all.1.y - expected_parent_all_y).abs() < 1e-3);

        // KeysOnly: users visible = [id(0), email(1)]; invites visible = [id(0), target_email(1)].
        let edges_keys = route_edges(&graph, &layout, DetailLevel::KeysOnly);
        assert_eq!(edges_keys.len(), 1);
        let trunk_keys = edges_keys[0]
            .segments
            .iter()
            .find_map(|seg| match *seg {
                PathSegment::Cubic(p0, _, _, p3) => Some((p0, p3)),
                _ => None,
            })
            .expect("expected cubic trunk");
        let expected_child_keys_y = invites_card.y + HEADER_H + 1.5 * ROW_H;
        let expected_parent_keys_y = users_card.y + HEADER_H + 1.5 * ROW_H;
        assert!((trunk_keys.0.y - expected_child_keys_y).abs() < 1e-3);
        assert!((trunk_keys.1.y - expected_parent_keys_y).abs() < 1e-3);
    }

    #[test]
    fn flips_left_right_ports_when_dragged_and_uses_c_curve_when_stacked() {
        let parent = tbl(
            "parent",
            vec![col("id", "integer", false, true)],
            vec![],
            vec![],
        );
        let child = tbl(
            "child",
            vec![
                col("id", "integer", false, true),
                col("parent_id", "integer", false, false),
            ],
            vec![],
            vec![fk(&["parent_id"], "parent", &["id"])],
        );
        let graph = build_er_graph(EngineKind::Sqlite, "main", &[parent, child], None);

        // 1) parent left of child: parent.right -> child.left
        let p_rect = CardRect {
            table_id: "parent".into(),
            x: 40.0,
            y: 40.0,
            w: 200.0,
            h: 80.0,
        };
        let c_rect = CardRect {
            table_id: "child".into(),
            x: 340.0,
            y: 40.0,
            w: 200.0,
            h: 100.0,
        };
        let layout_lr = make_layout(vec![p_rect.clone(), c_rect.clone()]);
        let edges_lr = route_edges(&graph, &layout_lr, DetailLevel::AllColumns);
        assert_eq!(edges_lr.len(), 1);
        assert_eq!(edges_lr[0].parent_side, EdgeSide::Right);
        assert_eq!(edges_lr[0].child_side, EdgeSide::Left);
        let (p0, p3) = edges_lr[0]
            .segments
            .iter()
            .find_map(|s| match *s {
                PathSegment::Cubic(p0, _, _, p3) => Some((p0, p3)),
                _ => None,
            })
            .unwrap();
        assert!((p0.x - c_rect.x).abs() < 1e-3);
        assert!((p3.x - p_rect.right()).abs() < 1e-3);

        // 2) child dragged left of parent: child.right -> parent.left
        let c_left = CardRect {
            table_id: "child".into(),
            x: 40.0,
            y: 40.0,
            w: 200.0,
            h: 100.0,
        };
        let p_right = CardRect {
            table_id: "parent".into(),
            x: 340.0,
            y: 40.0,
            w: 200.0,
            h: 80.0,
        };
        let layout_rl = make_layout(vec![p_right.clone(), c_left.clone()]);
        let edges_rl = route_edges(&graph, &layout_rl, DetailLevel::AllColumns);
        assert_eq!(edges_rl[0].child_side, EdgeSide::Right);
        assert_eq!(edges_rl[0].parent_side, EdgeSide::Left);
        let (p0, p3) = edges_rl[0]
            .segments
            .iter()
            .find_map(|s| match *s {
                PathSegment::Cubic(p0, _, _, p3) => Some((p0, p3)),
                _ => None,
            })
            .unwrap();
        assert!((p0.x - c_left.right()).abs() < 1e-3);
        assert!((p3.x - p_right.x).abs() < 1e-3);

        // 3) horizontally overlapping (stacked vertically): both exit Right, C-curve beyond max(right)
        let p_top = CardRect {
            table_id: "parent".into(),
            x: 100.0,
            y: 40.0,
            w: 240.0,
            h: 80.0,
        };
        let c_bot = CardRect {
            table_id: "child".into(),
            x: 110.0,
            y: 180.0,
            w: 200.0,
            h: 100.0,
        };
        let max_right = p_top.right().max(c_bot.right());
        let layout_stacked = make_layout(vec![p_top.clone(), c_bot.clone()]);
        let edges_stacked = route_edges(&graph, &layout_stacked, DetailLevel::AllColumns);
        assert_eq!(edges_stacked[0].child_side, EdgeSide::Right);
        assert_eq!(edges_stacked[0].parent_side, EdgeSide::Right);
        let (p0, c1, c2, p3) = edges_stacked[0]
            .segments
            .iter()
            .find_map(|s| match *s {
                PathSegment::Cubic(p0, c1, c2, p3) => Some((p0, c1, c2, p3)),
                _ => None,
            })
            .unwrap();
        assert!((p0.x - c_bot.right()).abs() < 1e-3);
        assert!((p3.x - p_top.right()).abs() < 1e-3);
        assert!(
            c1.x > max_right,
            "c1.x {} should exceed max_right {}",
            c1.x,
            max_right
        );
        assert!(
            c2.x > max_right,
            "c2.x {} should exceed max_right {}",
            c2.x,
            max_right
        );
    }

    #[test]
    fn composite_fk_emits_stubs_collector_bars_and_single_trunk() {
        let parent = tbl(
            "tenants",
            vec![
                col("org_id", "integer", false, true),
                col("user_id", "integer", false, true),
            ],
            vec![],
            vec![],
        );
        let child = tbl(
            "memberships",
            vec![
                col("id", "integer", false, true),
                col("org_id", "integer", false, false),
                col("user_id", "integer", false, false),
            ],
            vec![],
            vec![fk(
                &["org_id", "user_id"],
                "tenants",
                &["org_id", "user_id"],
            )],
        );

        let graph = build_er_graph(EngineKind::Sqlite, "main", &[parent, child], None);
        let p_rect = CardRect {
            table_id: "tenants".into(),
            x: 40.0,
            y: 40.0,
            w: 200.0,
            h: 100.0,
        };
        let c_rect = CardRect {
            table_id: "memberships".into(),
            x: 360.0,
            y: 60.0,
            w: 200.0,
            h: 120.0,
        };
        let layout = make_layout(vec![p_rect.clone(), c_rect.clone()]);

        let edges = route_edges(&graph, &layout, DetailLevel::AllColumns);
        assert_eq!(edges.len(), 1);
        let edge = &edges[0];

        let cubics: Vec<_> = edge
            .segments
            .iter()
            .filter(|s| matches!(s, PathSegment::Cubic(..)))
            .collect();
        assert_eq!(cubics.len(), 1, "expected 1 cubic trunk");

        let child_edge_x = c_rect.x;
        let parent_edge_x = p_rect.right();
        let child_stubs: Vec<_> = edge
            .segments
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    PathSegment::Line(a, b)
                        if (a.y - b.y).abs() < 1e-3 && (a.x - child_edge_x).abs() < 1e-3 && (b.x - a.x).abs() > 5.0
                )
            })
            .collect();
        let parent_stubs: Vec<_> = edge
            .segments
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    PathSegment::Line(a, b)
                        if (a.y - b.y).abs() < 1e-3 && (a.x - parent_edge_x).abs() < 1e-3 && (b.x - a.x).abs() > 5.0
                )
            })
            .collect();
        assert_eq!(child_stubs.len(), 2, "expected 2 child stubs");
        assert_eq!(parent_stubs.len(), 2, "expected 2 parent stubs");

        let child_stub_x = match child_stubs[0] {
            PathSegment::Line(_, b) => b.x,
            _ => unreachable!(),
        };
        let parent_stub_x = match parent_stubs[0] {
            PathSegment::Line(_, b) => b.x,
            _ => unreachable!(),
        };

        let child_collectors: Vec<_> = edge
            .segments
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    PathSegment::Line(a, b)
                        if (a.x - child_stub_x).abs() < 1e-3
                            && (b.x - child_stub_x).abs() < 1e-3
                            && (b.y - a.y).abs() > ROW_H * 0.5
                )
            })
            .collect();
        let parent_collectors: Vec<_> = edge
            .segments
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    PathSegment::Line(a, b)
                        if (a.x - parent_stub_x).abs() < 1e-3
                            && (b.x - parent_stub_x).abs() < 1e-3
                            && (b.y - a.y).abs() > ROW_H * 0.5
                )
            })
            .collect();
        assert_eq!(child_collectors.len(), 1, "expected 1 child collector bar");
        assert_eq!(
            parent_collectors.len(),
            1,
            "expected 1 parent collector bar"
        );
    }

    #[test]
    fn self_referencing_fk_loops_outside_right_edge() {
        let employees = tbl(
            "employees",
            vec![
                col("id", "integer", false, true),
                col("name", "text", false, false),
                col("manager_id", "integer", true, false),
            ],
            vec![],
            vec![fk(&["manager_id"], "employees", &["id"])],
        );

        let graph = build_er_graph(EngineKind::Sqlite, "main", &[employees], None);
        let rect = CardRect {
            table_id: "employees".into(),
            x: 80.0,
            y: 50.0,
            w: 220.0,
            h: 120.0,
        };
        let layout = make_layout(vec![rect.clone()]);

        let edges = route_edges(&graph, &layout, DetailLevel::AllColumns);
        assert_eq!(edges.len(), 1);
        let edge = &edges[0];
        assert_eq!(edge.child_side, EdgeSide::Right);
        assert_eq!(edge.parent_side, EdgeSide::Right);

        let (p0, c1, c2, p3) = edge
            .segments
            .iter()
            .find_map(|s| match *s {
                PathSegment::Cubic(p0, c1, c2, p3) => Some((p0, c1, c2, p3)),
                _ => None,
            })
            .expect("expected cubic self-loop");

        let expected_child_y = rect.y + HEADER_H + 2.5 * ROW_H;
        let expected_parent_y = rect.y + HEADER_H + 0.5 * ROW_H;
        assert!((p0.y - expected_child_y).abs() < 1e-3);
        assert!((p3.y - expected_parent_y).abs() < 1e-3);
        assert!(p0.x >= rect.right() - 1e-3);
        assert!(c1.x > rect.right());
        assert!(c2.x > rect.right());
        assert!(p3.x >= rect.right() - 1e-3);
        assert!(!edge.hit_polyline.is_empty());
        for pt in &edge.hit_polyline {
            assert!(
                pt.x >= rect.right() - 1e-3,
                "loop sample point {:?} should be >= right {}",
                pt,
                rect.right()
            );
        }
    }

    #[test]
    fn crows_foot_markers_match_all_four_cardinalities() {
        let anchor = Pt::new(200.0, 100.0);

        let (one_segs, one_circles) = crows_foot_geometry(anchor, 1.0, Cardinality::One);
        assert_eq!(one_segs.len(), 2, "One should emit 2 perpendicular ticks");
        assert_eq!(one_circles.len(), 0);
        for seg in &one_segs {
            match *seg {
                PathSegment::Line(a, b) => assert!((a.x - b.x).abs() < 1e-3),
                PathSegment::Cubic(..) => panic!("unexpected cubic in marker"),
            }
        }

        let (zo_segs, zo_circles) = crows_foot_geometry(anchor, 1.0, Cardinality::ZeroOrOne);
        assert_eq!(
            zo_segs.len(),
            1,
            "ZeroOrOne should emit 1 perpendicular tick"
        );
        assert_eq!(zo_circles.len(), 1, "ZeroOrOne should emit 1 circle");

        let (zm_segs, zm_circles) = crows_foot_geometry(anchor, 1.0, Cardinality::ZeroOrMany);
        assert_eq!(
            zm_segs.len(),
            3,
            "ZeroOrMany should emit 3-prong crow's foot"
        );
        assert_eq!(zm_circles.len(), 1, "ZeroOrMany should emit 1 circle");

        let (om_segs, om_circles) = crows_foot_geometry(anchor, 1.0, Cardinality::OneOrMany);
        assert_eq!(
            om_segs.len(),
            4,
            "OneOrMany should emit 1 tick + 3-prong crow's foot"
        );
        assert_eq!(om_circles.len(), 0);
    }

    #[test]
    fn hit_test_edge_hits_curve_midpoint_and_misses_far_point() {
        let parent = tbl(
            "parent",
            vec![col("id", "integer", false, true)],
            vec![],
            vec![],
        );
        let child = tbl(
            "child",
            vec![
                col("id", "integer", false, true),
                col("parent_id", "integer", false, false),
            ],
            vec![],
            vec![fk(&["parent_id"], "parent", &["id"])],
        );
        let graph = build_er_graph(EngineKind::Sqlite, "main", &[parent, child], None);
        let p_rect = CardRect {
            table_id: "parent".into(),
            x: 40.0,
            y: 40.0,
            w: 200.0,
            h: 80.0,
        };
        let c_rect = CardRect {
            table_id: "child".into(),
            x: 340.0,
            y: 120.0,
            w: 200.0,
            h: 100.0,
        };
        let layout = make_layout(vec![p_rect, c_rect]);
        let edges = route_edges(&graph, &layout, DetailLevel::AllColumns);
        assert_eq!(edges.len(), 1);

        let (p0, c1, c2, p3) = edges[0]
            .segments
            .iter()
            .find_map(|s| match *s {
                PathSegment::Cubic(p0, c1, c2, p3) => Some((p0, c1, c2, p3)),
                _ => None,
            })
            .unwrap();
        let mid = eval_cubic(p0, c1, c2, p3, 0.5);

        let hit = hit_test_edge(&edges, mid, 8.0);
        assert_eq!(hit.as_deref(), Some(edges[0].relation_id.as_str()));

        let far = Pt::new(mid.x, mid.y + 40.0);
        assert_eq!(hit_test_edge(&edges, far, 8.0), None);
    }

    #[test]
    fn omits_edges_when_endpoint_missing_and_staggers_parallel_fks() {
        let parent = tbl(
            "users",
            vec![col("id", "integer", false, true)],
            vec![],
            vec![],
        );
        let child = tbl(
            "messages",
            vec![
                col("id", "integer", false, true),
                col("sender_id", "integer", false, false),
                col("recipient_id", "integer", false, false),
            ],
            vec![],
            vec![
                fk(&["sender_id"], "users", &["id"]),
                fk(&["recipient_id"], "users", &["id"]),
            ],
        );
        let graph = build_er_graph(EngineKind::Sqlite, "main", &[parent, child], None);

        // Only child is in layout -> 0 routed edges (focus mode / hidden table).
        let c_rect = CardRect {
            table_id: "messages".into(),
            x: 360.0,
            y: 40.0,
            w: 200.0,
            h: 110.0,
        };
        let partial_layout = make_layout(vec![c_rect.clone()]);
        assert!(route_edges(&graph, &partial_layout, DetailLevel::AllColumns).is_empty());

        // Both present -> 2 routed edges with staggered cubic control handles (+14.0).
        let p_rect = CardRect {
            table_id: "users".into(),
            x: 40.0,
            y: 40.0,
            w: 200.0,
            h: 80.0,
        };
        let full_layout = make_layout(vec![p_rect, c_rect]);
        let edges = route_edges(&graph, &full_layout, DetailLevel::AllColumns);
        assert_eq!(edges.len(), 2);

        let c1_x_0 = edges[0]
            .segments
            .iter()
            .find_map(|s| match *s {
                PathSegment::Cubic(_, c1, _, _) => Some(c1.x),
                _ => None,
            })
            .unwrap();
        let c1_x_1 = edges[1]
            .segments
            .iter()
            .find_map(|s| match *s {
                PathSegment::Cubic(_, c1, _, _) => Some(c1.x),
                _ => None,
            })
            .unwrap();
        assert!(((c1_x_0 - c1_x_1).abs() - PARALLEL_HANDLE_STEP).abs() < 1e-3);
    }

    #[test]
    fn routed_edge_bounds_enclose_all_segments_and_circles() {
        let users = tbl(
            "users",
            vec![col("id", "integer", false, true)],
            vec![],
            vec![],
        );
        let orders = tbl(
            "orders",
            vec![
                col("id", "integer", false, true),
                col("user_id", "integer", true, false),
            ],
            vec![],
            vec![fk(&["user_id"], "users", &["id"])],
        );
        let graph = build_er_graph(EngineKind::Sqlite, "main", &[users, orders], None);
        let layout = make_layout(vec![
            CardRect {
                table_id: "users".into(),
                x: 40.0,
                y: 40.0,
                w: 200.0,
                h: 60.0,
            },
            CardRect {
                table_id: "orders".into(),
                x: 340.0,
                y: 80.0,
                w: 200.0,
                h: 90.0,
            },
        ]);
        let edges = route_edges(&graph, &layout, DetailLevel::AllColumns);
        assert_eq!(edges.len(), 1);
        let e = &edges[0];
        let (min_x, min_y, max_x, max_y) = e.bounds;
        for seg in &e.segments {
            match *seg {
                PathSegment::Line(a, b) => {
                    for p in [a, b] {
                        assert!(p.x >= min_x && p.x <= max_x);
                        assert!(p.y >= min_y && p.y <= max_y);
                    }
                }
                PathSegment::Cubic(p0, c1, c2, p3) => {
                    for p in [p0, c1, c2, p3] {
                        assert!(p.x >= min_x && p.x <= max_x);
                        assert!(p.y >= min_y && p.y <= max_y);
                    }
                }
            }
        }
        for c in &e.circles {
            assert!(c.center.x - c.radius >= min_x && c.center.x + c.radius <= max_x);
            assert!(c.center.y - c.radius >= min_y && c.center.y + c.radius <= max_y);
        }
        assert!(bounds_intersect(e.bounds, (200.0, 50.0, 300.0, 120.0)));
        assert!(!bounds_intersect(e.bounds, (900.0, 900.0, 1000.0, 1000.0)));
    }

    #[test]
    fn update_edges_for_table_matches_full_route_edges_after_drag() {
        let users = tbl(
            "users",
            vec![col("id", "integer", false, true)],
            vec![],
            vec![],
        );
        let orders = tbl(
            "orders",
            vec![
                col("id", "integer", false, true),
                col("user_id", "integer", false, false),
            ],
            vec![],
            vec![fk(&["user_id"], "users", &["id"])],
        );
        let items = tbl(
            "items",
            vec![
                col("id", "integer", false, true),
                col("order_id", "integer", false, false),
            ],
            vec![],
            vec![fk(&["order_id"], "orders", &["id"])],
        );
        let graph = build_er_graph(EngineKind::Sqlite, "main", &[users, orders, items], None);
        let mut layout = make_layout(vec![
            CardRect {
                table_id: "users".into(),
                x: 40.0,
                y: 40.0,
                w: 200.0,
                h: 60.0,
            },
            CardRect {
                table_id: "orders".into(),
                x: 340.0,
                y: 40.0,
                w: 200.0,
                h: 90.0,
            },
            CardRect {
                table_id: "items".into(),
                x: 640.0,
                y: 40.0,
                w: 200.0,
                h: 90.0,
            },
        ]);
        let mut edges = route_edges(&graph, &layout, DetailLevel::AllColumns);
        // Drag `items` far to the left of `orders` (flips sides) and down.
        let items_card = layout.card_mut("items").unwrap();
        items_card.x = 20.0;
        items_card.y = 260.0;

        update_edges_for_table(&mut edges, &graph, &layout, DetailLevel::AllColumns, "items");
        let full = route_edges(&graph, &layout, DetailLevel::AllColumns);
        assert_eq!(edges, full);
    }
}
