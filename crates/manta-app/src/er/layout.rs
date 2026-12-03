//! GPUI-free Sugiyama auto-layout, cluster packing, refresh merge, and focus subgraph.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use rust_sugiyama::configure::Config;

use crate::er::model::{DetailLevel, ErGraph, ErTable};
use crate::er::{CARD_PAD_B, FOOTER_H, HEADER_H, MAX_CARD_W, MIN_CARD_W, ROW_H};

/// Horizontal clearance between Sugiyama layers (logical px).
pub const H_GAP: f32 = 88.0;
/// Vertical clearance between cards in the same layer (logical px).
pub const V_GAP: f32 = 32.0;
/// Clearance between connected cluster bounding boxes and the isolated grid (logical px).
pub const CLUSTER_GAP: f32 = 72.0;
/// Outer canvas padding around the diagram (logical px).
pub const CANVAS_PAD: f32 = 32.0;
/// Number of columns in the isolated tables grid.
pub const ISOLATED_COLS: usize = 4;
/// Horizontal gap between isolated cards (logical px).
pub const ISOLATED_GAP_X: f32 = 28.0;
/// Vertical gap between isolated cards (logical px).
pub const ISOLATED_GAP_Y: f32 = 24.0;
/// Minimum clearance enforced between cards in a connected component (logical px).
const SEPARATION_GAP: f32 = 12.0;
/// Minimum zoom factor supported by the canvas.
pub const ZOOM_MIN: f32 = 0.25;
/// Maximum zoom factor supported by the canvas.
pub const ZOOM_MAX: f32 = 2.0;
/// Minimum zoom factor used on initial auto-fit.
pub const AUTO_FIT_MIN: f32 = 0.45;

/// Axis-aligned bounding box of a single table card in world coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct CardRect {
    pub table_id: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl CardRect {
    /// Right edge (`x + w`).
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge (`y + h`).
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// Horizontal center (`x + w / 2`).
    pub fn center_x(&self) -> f32 {
        self.x + self.w * 0.5
    }

    /// Vertical center (`y + h / 2`).
    pub fn center_y(&self) -> f32 {
        self.y + self.h * 0.5
    }

    /// Returns true if `self` and `other` overlap when expanded by `padding` logical px.
    pub fn overlaps(&self, other: &Self, padding: f32) -> bool {
        self.x < other.right() + padding
            && self.right() + padding > other.x
            && self.y < other.bottom() + padding
            && self.bottom() + padding > other.y
    }
}

/// Complete layout of visible ER table cards and overall canvas bounds.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ErLayout {
    pub cards: HashMap<String, CardRect>,
    pub bounds: (f32, f32),
}

impl ErLayout {
    /// Looks up a table's [`CardRect`] by `table_id`.
    pub fn card(&self, table_id: &str) -> Option<&CardRect> {
        self.cards.get(table_id)
    }

    /// Mutably looks up a table's [`CardRect`] by `table_id`.
    pub fn card_mut(&mut self, table_id: &str) -> Option<&mut CardRect> {
        self.cards.get_mut(table_id)
    }

    /// Returns all cards sorted deterministically by `table_id`.
    pub fn ordered_cards(&self) -> Vec<&CardRect> {
        let mut out: Vec<&CardRect> = self.cards.values().collect();
        out.sort_by(|a, b| a.table_id.cmp(&b.table_id));
        out
    }

    /// Recomputes `bounds` from the current `cards` map.
    pub fn recompute_bounds(&mut self) {
        if self.cards.is_empty() {
            self.bounds = (0.0, 0.0);
            return;
        }
        let max_r = self
            .cards
            .values()
            .map(CardRect::right)
            .fold(0.0_f32, f32::max);
        let max_b = self
            .cards
            .values()
            .map(CardRect::bottom)
            .fold(0.0_f32, f32::max);
        self.bounds = (max_r + CANVAS_PAD, max_b + CANVAS_PAD);
    }
}

/// Text measurement callbacks for GPUI-free card width calculation.
pub struct LayoutMetrics<'a> {
    pub measure_header: &'a dyn Fn(&str) -> f32,
    pub measure_col: &'a dyn Fn(&str) -> f32,
    pub measure_type: &'a dyn Fn(&str) -> f32,
}

fn estimate_header_width(s: &str) -> f32 {
    s.chars().count() as f32 * 8.0
}

fn estimate_col_width(s: &str) -> f32 {
    s.chars().count() as f32 * 7.2
}

fn estimate_type_width(s: &str) -> f32 {
    s.chars().count() as f32 * 6.5
}

impl LayoutMetrics<'static> {
    /// Heuristic monospace estimator used in tests and headless SVG export.
    pub fn monospace_estimate() -> Self {
        Self {
            measure_header: &estimate_header_width,
            measure_col: &estimate_col_width,
            measure_type: &estimate_type_width,
        }
    }
}

/// Computes `(width, height)` for `table` under `detail` and `metrics`.
pub fn measure_card(
    table: &ErTable,
    detail: DetailLevel,
    metrics: &LayoutMetrics<'_>,
) -> (f32, f32) {
    let visible = table.visible_columns(detail);
    let header_w = (metrics.measure_header)(&table.name) + 48.0;
    let rows_w = visible
        .iter()
        .map(|(_, col)| {
            (metrics.measure_col)(&col.name) + (metrics.measure_type)(&col.data_type) + 60.0
        })
        .fold(0.0_f32, f32::max);
    let w = header_w.max(rows_w).clamp(MIN_CARD_W, MAX_CARD_W);

    let hidden = table.columns.len().saturating_sub(visible.len());
    let footer_h = if detail == DetailLevel::KeysOnly && hidden > 0 {
        FOOTER_H
    } else {
        0.0
    };
    let h = HEADER_H + visible.len() as f32 * ROW_H + footer_h + CARD_PAD_B;
    (w, h)
}

/// Computes a Sugiyama Left-to-Right layout for connected clusters plus a 4-column
/// grid for isolated tables (when `show_isolated == true`).
pub fn compute_layout(
    graph: &ErGraph,
    detail: DetailLevel,
    show_isolated: bool,
    metrics: &LayoutMetrics<'_>,
) -> ErLayout {
    let mut layout = ErLayout::default();
    if graph.tables.is_empty() {
        return layout;
    }

    let (components, isolated_indices) = partition_graph(graph);

    // Lay out each connected component with Sugiyama LR and shelf-pack their bounding boxes.
    let component_layouts: Vec<(Vec<CardRect>, f32, f32)> = components
        .iter()
        .map(|comp| layout_component(graph, comp, detail, metrics))
        .collect();

    let connected_max_right = shelf_pack_components(&component_layouts, &mut layout.cards);

    if show_isolated && !isolated_indices.is_empty() {
        let start_x = connected_max_right.map_or(CANVAS_PAD, |r| r + CLUSTER_GAP);
        place_isolated_grid(
            graph,
            &isolated_indices,
            detail,
            metrics,
            start_x,
            CANVAS_PAD,
            &mut layout.cards,
        );
    }

    layout.recompute_bounds();
    layout
}

fn partition_graph(graph: &ErGraph) -> (Vec<Vec<usize>>, Vec<usize>) {
    let n = graph.tables.len();
    let table_index: HashMap<&str, usize> = graph
        .tables
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.as_str(), i))
        .collect();

    let mut adj = vec![Vec::new(); n];
    for rel in &graph.relations {
        let (Some(&u), Some(&v)) = (
            table_index.get(rel.child_table.as_str()),
            table_index.get(rel.parent_table.as_str()),
        ) else {
            continue;
        };
        if u != v {
            adj[u].push(v);
            adj[v].push(u);
        }
    }

    let mut visited = vec![false; n];
    let mut components = Vec::new();
    let mut isolated = Vec::new();
    let mut queue = VecDeque::new();

    for start in 0..n {
        if graph.tables[start].isolated {
            isolated.push(start);
            continue;
        }
        if visited[start] {
            continue;
        }
        visited[start] = true;
        queue.push_back(start);
        let mut comp = Vec::new();
        while let Some(u) = queue.pop_front() {
            comp.push(u);
            for &v in &adj[u] {
                if !visited[v] && !graph.tables[v].isolated {
                    visited[v] = true;
                    queue.push_back(v);
                }
            }
        }
        comp.sort_by(|&a, &b| graph.tables[a].id.cmp(&graph.tables[b].id));
        components.push(comp);
    }

    components.sort_by(|a, b| {
        let min_a = a
            .first()
            .map(|&i| graph.tables[i].id.as_str())
            .unwrap_or("");
        let min_b = b
            .first()
            .map(|&i| graph.tables[i].id.as_str())
            .unwrap_or("");
        b.len().cmp(&a.len()).then_with(|| min_a.cmp(min_b))
    });
    isolated.sort_by(|&a, &b| graph.tables[a].id.cmp(&graph.tables[b].id));

    (components, isolated)
}

fn layout_component(
    graph: &ErGraph,
    comp: &[usize],
    detail: DetailLevel,
    metrics: &LayoutMetrics<'_>,
) -> (Vec<CardRect>, f32, f32) {
    let sizes: Vec<(f32, f32)> = comp
        .iter()
        .map(|&idx| measure_card(&graph.tables[idx], detail, metrics))
        .collect();

    if comp.len() == 1 {
        let (w, h) = sizes[0];
        let rect = CardRect {
            table_id: graph.tables[comp[0]].id.clone(),
            x: 0.0,
            y: 0.0,
            w,
            h,
        };
        return (vec![rect], w, h);
    }

    let local_by_id: HashMap<&str, usize> = comp
        .iter()
        .enumerate()
        .map(|(local, &idx)| (graph.tables[idx].id.as_str(), local))
        .collect();

    let vertices: Vec<(u32, (f64, f64))> = sizes
        .iter()
        .enumerate()
        .map(|(local, &(w, h))| {
            // Swap (w, h) -> (h + V_GAP, w + H_GAP) so TB Sugiyama maps to LR flow.
            (local as u32, ((h + V_GAP) as f64, (w + H_GAP) as f64))
        })
        .collect();

    let mut edge_set = BTreeSet::new();
    for rel in &graph.relations {
        let (Some(&p_local), Some(&c_local)) = (
            local_by_id.get(rel.parent_table.as_str()),
            local_by_id.get(rel.child_table.as_str()),
        ) else {
            continue;
        };
        if p_local != c_local {
            edge_set.insert((p_local as u32, c_local as u32));
        }
    }
    let edges: Vec<(u32, u32)> = edge_set.into_iter().collect();

    let config = Config {
        vertex_spacing: 32.0,
        minimum_length: 1,
        transpose: true,
        ..Default::default()
    };

    let subgraphs = rust_sugiyama::from_vertices_and_edges(&vertices, &edges, &config);

    let mut centers = vec![(0.0_f32, 0.0_f32); comp.len()];
    for (nodes, _, _) in subgraphs {
        for (id, (sug_x, sug_y)) in nodes {
            if let Some(slot) = centers.get_mut(id) {
                // Swap (sug_x, sug_y) -> (sug_y, sug_x) for LR flow.
                let cx = if sug_y.is_finite() { sug_y as f32 } else { 0.0 };
                let cy = if sug_x.is_finite() { sug_x as f32 } else { 0.0 };
                *slot = (cx, cy);
            }
        }
    }

    let mut rects: Vec<CardRect> = comp
        .iter()
        .enumerate()
        .map(|(local, &idx)| {
            let (w, h) = sizes[local];
            let (cx, cy) = centers[local];
            CardRect {
                table_id: graph.tables[idx].id.clone(),
                x: cx - w * 0.5,
                y: cy - h * 0.5,
                w,
                h,
            }
        })
        .collect();

    resolve_overlaps(&mut rects, SEPARATION_GAP);
    let (comp_w, comp_h) = normalize_origin(&mut rects);
    (rects, comp_w, comp_h)
}

fn resolve_overlaps(rects: &mut [CardRect], min_gap: f32) {
    rects.sort_by(|a, b| {
        a.x.total_cmp(&b.x)
            .then_with(|| a.y.total_cmp(&b.y))
            .then_with(|| a.table_id.cmp(&b.table_id))
    });

    let max_passes = rects.len().saturating_mul(rects.len()).saturating_add(32);
    for _ in 0..max_passes {
        let mut moved = false;
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                if rects[i].overlaps(&rects[j], min_gap) {
                    let (left, right) = rects.split_at_mut(j);
                    let a = &left[i];
                    let b = &mut right[0];
                    let push_x = (a.right() + min_gap) - b.x;
                    let push_y = (a.bottom() + min_gap) - b.y;
                    if push_y > 0.0 && (push_x <= 0.0 || push_y <= push_x) {
                        b.y = a.bottom() + min_gap;
                    } else {
                        b.x = a.right() + min_gap;
                    }
                    moved = true;
                }
            }
        }
        if !moved {
            break;
        }
    }
}

fn normalize_origin(rects: &mut [CardRect]) -> (f32, f32) {
    if rects.is_empty() {
        return (0.0, 0.0);
    }
    let min_x = rects.iter().map(|r| r.x).fold(f32::INFINITY, f32::min);
    let min_y = rects.iter().map(|r| r.y).fold(f32::INFINITY, f32::min);
    let mut max_r = 0.0_f32;
    let mut max_b = 0.0_f32;
    for r in rects.iter_mut() {
        r.x -= min_x;
        r.y -= min_y;
        max_r = max_r.max(r.right());
        max_b = max_b.max(r.bottom());
    }
    (max_r, max_b)
}

fn shelf_pack_components(
    components: &[(Vec<CardRect>, f32, f32)],
    out: &mut HashMap<String, CardRect>,
) -> Option<f32> {
    if components.is_empty() {
        return None;
    }

    let total_area: f32 = components.iter().map(|(_, w, h)| w * h).sum();
    let max_comp_w: f32 = components
        .iter()
        .map(|(_, w, _)| *w)
        .fold(0.0_f32, f32::max);
    let target_w = (total_area * 1.6).sqrt().max(max_comp_w);

    let mut shelf_x = 0.0_f32;
    let mut shelf_y = 0.0_f32;
    let mut shelf_h = 0.0_f32;
    let mut max_right = 0.0_f32;

    for (rects, comp_w, comp_h) in components {
        if shelf_x > 0.0 && shelf_x + comp_w > target_w {
            shelf_x = 0.0;
            shelf_y += shelf_h + CLUSTER_GAP;
            shelf_h = 0.0;
        }

        let ox = CANVAS_PAD + shelf_x;
        let oy = CANVAS_PAD + shelf_y;
        for r in rects {
            let mut placed = r.clone();
            placed.x += ox;
            placed.y += oy;
            max_right = max_right.max(placed.right());
            out.insert(placed.table_id.clone(), placed);
        }

        shelf_x += comp_w + CLUSTER_GAP;
        shelf_h = shelf_h.max(*comp_h);
    }

    Some(max_right)
}

fn place_isolated_grid(
    graph: &ErGraph,
    isolated_indices: &[usize],
    detail: DetailLevel,
    metrics: &LayoutMetrics<'_>,
    start_x: f32,
    start_y: f32,
    out: &mut HashMap<String, CardRect>,
) {
    let rows = isolated_indices.len().div_ceil(ISOLATED_COLS);
    let mut col_widths = [0.0_f32; ISOLATED_COLS];
    let mut row_heights = vec![0.0_f32; rows];
    let mut measured = Vec::with_capacity(isolated_indices.len());

    for (pos, &idx) in isolated_indices.iter().enumerate() {
        let table = &graph.tables[idx];
        let (w, h) = measure_card(table, detail, metrics);
        let col = pos % ISOLATED_COLS;
        let row = pos / ISOLATED_COLS;
        col_widths[col] = col_widths[col].max(w);
        row_heights[row] = row_heights[row].max(h);
        measured.push((table.id.clone(), w, h));
    }

    let mut col_x = [0.0_f32; ISOLATED_COLS];
    let mut cx = start_x;
    for c in 0..ISOLATED_COLS {
        col_x[c] = cx;
        cx += col_widths[c] + ISOLATED_GAP_X;
    }

    let mut row_y = Vec::with_capacity(rows);
    let mut cy = start_y;
    for rh in row_heights {
        row_y.push(cy);
        cy += rh + ISOLATED_GAP_Y;
    }

    for (pos, (table_id, w, h)) in measured.into_iter().enumerate() {
        let col = pos % ISOLATED_COLS;
        let row = pos / ISOLATED_COLS;
        out.insert(
            table_id.clone(),
            CardRect {
                table_id,
                x: col_x[col],
                y: row_y[row],
                w,
                h,
            },
        );
    }
}

/// Merges saved card `[x, y]` positions into a freshly computed `auto` layout:
/// surviving tables keep their exact saved positions, dropped tables are pruned,
/// and newly added tables are placed cleanly to the right of existing bounds with zero overlap.
pub fn merge_saved_positions(auto: ErLayout, saved: &HashMap<String, [f32; 2]>) -> ErLayout {
    if auto.cards.is_empty() || saved.is_empty() {
        return auto;
    }

    let mut preserved = Vec::new();
    let mut unplaced = Vec::new();

    for (id, mut rect) in auto.cards {
        if let Some(&[sx, sy]) = saved.get(&id)
            && sx.is_finite()
            && sy.is_finite()
        {
            rect.x = sx;
            rect.y = sy;
            preserved.push(rect);
        } else {
            unplaced.push(rect);
        }
    }

    if preserved.is_empty() {
        // Reconstruct unchanged auto layout when no surviving table had a saved position.
        let mut out = ErLayout::default();
        for rect in unplaced {
            out.cards.insert(rect.table_id.clone(), rect);
        }
        out.recompute_bounds();
        return out;
    }

    unplaced.sort_by(|a, b| a.table_id.cmp(&b.table_id));

    let max_right = preserved
        .iter()
        .map(CardRect::right)
        .fold(0.0_f32, f32::max);
    let col_h_limit = preserved
        .iter()
        .map(CardRect::bottom)
        .fold(0.0_f32, f32::max)
        .max(900.0);

    let mut cur_x = max_right + CLUSTER_GAP;
    let mut cur_y = CANVAS_PAD;
    let mut col_max_w = 0.0_f32;

    let mut out = ErLayout::default();
    for rect in preserved {
        out.cards.insert(rect.table_id.clone(), rect);
    }
    for mut rect in unplaced {
        if cur_y > CANVAS_PAD && cur_y + rect.h > col_h_limit {
            cur_x += col_max_w + ISOLATED_GAP_X;
            cur_y = CANVAS_PAD;
            col_max_w = 0.0;
        }
        rect.x = cur_x;
        rect.y = cur_y;
        col_max_w = col_max_w.max(rect.w);
        cur_y += rect.h + ISOLATED_GAP_Y;
        out.cards.insert(rect.table_id.clone(), rect);
    }

    out.recompute_bounds();
    out
}

/// Returns `anchor_table_id` plus its 1-hop direct foreign-key neighbor IDs.
pub fn focus_subgraph(graph: &ErGraph, anchor_table_id: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    if graph.table(anchor_table_id).is_some() {
        out.insert(anchor_table_id.to_string());
        out.extend(graph.neighbor_ids(anchor_table_id));
    }
    out
}

/// Returns the largest zoom in `[ZOOM_MIN, 1.0]` that fits `bounds` inside `viewport`.
pub fn fit_zoom(bounds: (f32, f32), viewport: (f32, f32)) -> f32 {
    if bounds.0 <= 0.0
        || bounds.1 <= 0.0
        || viewport.0 <= 0.0
        || viewport.1 <= 0.0
        || !bounds.0.is_finite()
        || !bounds.1.is_finite()
        || !viewport.0.is_finite()
        || !viewport.1.is_finite()
    {
        return 1.0;
    }
    (viewport.0 / bounds.0)
        .min(viewport.1 / bounds.1)
        .clamp(ZOOM_MIN, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::er::model::build_er_graph;
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, ForeignKeyInfo, ObjectSchema};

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
        foreign_keys: Vec<ForeignKeyInfo>,
    ) -> ObjectSchema {
        ObjectSchema {
            name: name.into(),
            schema: None,
            kind: "table".into(),
            columns,
            indexes: Vec::new(),
            foreign_keys,
        }
    }

    fn assert_no_overlaps(layout: &ErLayout) {
        let cards = layout.ordered_cards();
        for i in 0..cards.len() {
            assert!(
                cards[i].x.is_finite()
                    && cards[i].y.is_finite()
                    && cards[i].w.is_finite()
                    && cards[i].h.is_finite(),
                "non-finite rect for {}",
                cards[i].table_id
            );
            for j in (i + 1)..cards.len() {
                assert!(
                    !cards[i].overlaps(cards[j], 0.0),
                    "overlap between {:?} and {:?}",
                    cards[i],
                    cards[j]
                );
            }
        }
    }

    #[test]
    fn sugiyama_lr_layout_places_parents_left_of_children_with_no_overlap() {
        let users = tbl("users", vec![col("id", "int4", false, true)], vec![]);
        let products = tbl("products", vec![col("id", "int4", false, true)], vec![]);
        let orders = tbl(
            "orders",
            vec![
                col("id", "int4", false, true),
                col("user_id", "int4", false, false),
            ],
            vec![fk(&["user_id"], "users", &["id"])],
        );
        let order_items = tbl(
            "order_items",
            vec![
                col("id", "int4", false, true),
                col("order_id", "int4", false, false),
                col("product_id", "int4", false, false),
            ],
            vec![
                fk(&["order_id"], "orders", &["id"]),
                fk(&["product_id"], "products", &["id"]),
            ],
        );

        let graph = build_er_graph(
            EngineKind::Sqlite,
            "main",
            &[users, products, orders, order_items],
            None,
        );
        let layout = compute_layout(
            &graph,
            DetailLevel::AllColumns,
            true,
            &LayoutMetrics::monospace_estimate(),
        );

        assert_eq!(layout.cards.len(), 4);
        assert_no_overlaps(&layout);

        let u = layout.card("users").unwrap();
        let o = layout.card("orders").unwrap();
        let oi = layout.card("order_items").unwrap();
        assert!(u.x < o.x, "expected users.x ({}) < orders.x ({})", u.x, o.x);
        assert!(
            o.x < oi.x,
            "expected orders.x ({}) < order_items.x ({})",
            o.x,
            oi.x
        );
    }

    #[test]
    fn mutual_cycle_and_self_loop_do_not_panic_or_overlap() {
        let a = tbl(
            "a",
            vec![
                col("id", "int4", false, true),
                col("b_id", "int4", true, false),
                col("parent_a_id", "int4", true, false),
            ],
            vec![
                fk(&["b_id"], "b", &["id"]),
                fk(&["parent_a_id"], "a", &["id"]),
            ],
        );
        let b = tbl(
            "b",
            vec![
                col("id", "int4", false, true),
                col("a_id", "int4", true, false),
            ],
            vec![fk(&["a_id"], "a", &["id"])],
        );
        let c = tbl(
            "c",
            vec![
                col("id", "int4", false, true),
                col("e_id", "int4", true, false),
            ],
            vec![fk(&["e_id"], "e", &["id"])],
        );
        let d = tbl(
            "d",
            vec![
                col("id", "int4", false, true),
                col("c_id", "int4", true, false),
            ],
            vec![fk(&["c_id"], "c", &["id"])],
        );
        let e = tbl(
            "e",
            vec![
                col("id", "int4", false, true),
                col("d_id", "int4", true, false),
            ],
            vec![fk(&["d_id"], "d", &["id"])],
        );

        let graph = build_er_graph(EngineKind::Sqlite, "main", &[a, b, c, d, e], None);
        let layout = compute_layout(
            &graph,
            DetailLevel::AllColumns,
            true,
            &LayoutMetrics::monospace_estimate(),
        );

        assert_eq!(layout.cards.len(), 5);
        assert_no_overlaps(&layout);
    }

    #[test]
    fn multiple_clusters_and_isolated_grid_never_overlap() {
        let objects = vec![
            // Cluster 1 (size 2)
            tbl("c1_p", vec![col("id", "int4", false, true)], vec![]),
            tbl(
                "c1_c",
                vec![
                    col("id", "int4", false, true),
                    col("p_id", "int4", false, false),
                ],
                vec![fk(&["p_id"], "c1_p", &["id"])],
            ),
            // Cluster 2 (size 2)
            tbl("c2_p", vec![col("id", "int4", false, true)], vec![]),
            tbl(
                "c2_c",
                vec![
                    col("id", "int4", false, true),
                    col("p_id", "int4", false, false),
                ],
                vec![fk(&["p_id"], "c2_p", &["id"])],
            ),
            // Cluster 3 (size 2)
            tbl("c3_p", vec![col("id", "int4", false, true)], vec![]),
            tbl(
                "c3_c",
                vec![
                    col("id", "int4", false, true),
                    col("p_id", "int4", false, false),
                ],
                vec![fk(&["p_id"], "c3_p", &["id"])],
            ),
            // 6 isolated tables
            tbl("iso_1", vec![col("id", "int4", false, true)], vec![]),
            tbl("iso_2", vec![col("id", "int4", false, true)], vec![]),
            tbl("iso_3", vec![col("id", "int4", false, true)], vec![]),
            tbl("iso_4", vec![col("id", "int4", false, true)], vec![]),
            tbl("iso_5", vec![col("id", "int4", false, true)], vec![]),
            tbl("iso_6", vec![col("id", "int4", false, true)], vec![]),
        ];

        let graph = build_er_graph(EngineKind::Sqlite, "main", &objects, None);
        let metrics = LayoutMetrics::monospace_estimate();

        let with_isolated = compute_layout(&graph, DetailLevel::AllColumns, true, &metrics);
        assert_eq!(with_isolated.cards.len(), 12);
        assert_no_overlaps(&with_isolated);

        let connected_max_right = ["c1_p", "c1_c", "c2_p", "c2_c", "c3_p", "c3_c"]
            .iter()
            .map(|id| with_isolated.card(id).unwrap().right())
            .fold(0.0_f32, f32::max);
        for i in 1..=6 {
            let iso = with_isolated.card(&format!("iso_{i}")).unwrap();
            assert!(
                iso.x >= connected_max_right,
                "isolated table {} (x={}) should sit to the right of connected bounds ({})",
                iso.table_id,
                iso.x,
                connected_max_right
            );
        }

        let without_isolated = compute_layout(&graph, DetailLevel::AllColumns, false, &metrics);
        assert_eq!(without_isolated.cards.len(), 6);
        assert_no_overlaps(&without_isolated);
        for i in 1..=6 {
            assert!(without_isolated.card(&format!("iso_{i}")).is_none());
        }
    }

    #[test]
    fn refresh_merge_preserves_dragged_prunes_dropped_and_places_new_without_overlap() {
        let users = tbl("users", vec![col("id", "int4", false, true)], vec![]);
        let orders = tbl(
            "orders",
            vec![
                col("id", "int4", false, true),
                col("user_id", "int4", false, false),
            ],
            vec![fk(&["user_id"], "users", &["id"])],
        );
        let invoices = tbl(
            "invoices",
            vec![
                col("id", "int4", false, true),
                col("order_id", "int4", false, false),
            ],
            vec![fk(&["order_id"], "orders", &["id"])],
        );

        let graph = build_er_graph(EngineKind::Sqlite, "main", &[users, orders, invoices], None);
        let auto = compute_layout(
            &graph,
            DetailLevel::AllColumns,
            true,
            &LayoutMetrics::monospace_estimate(),
        );

        let mut saved = HashMap::new();
        saved.insert("users".to_string(), [120.0, 240.0]);
        saved.insert("orders".to_string(), [540.0, 180.0]);
        saved.insert("legacy_table".to_string(), [999.0, 999.0]);

        let merged = merge_saved_positions(auto, &saved);
        assert_eq!(merged.cards.len(), 3);
        assert!(merged.card("legacy_table").is_none());

        let u = merged.card("users").unwrap();
        let o = merged.card("orders").unwrap();
        let inv = merged.card("invoices").unwrap();
        assert_eq!([u.x, u.y], [120.0, 240.0]);
        assert_eq!([o.x, o.y], [540.0, 180.0]);

        let max_saved_right = u.right().max(o.right());
        assert!(
            inv.x >= max_saved_right,
            "new table invoices.x ({}) should sit right of max(x+w) ({})",
            inv.x,
            max_saved_right
        );
        assert_no_overlaps(&merged);
    }

    #[test]
    fn focus_subgraph_returns_anchor_and_one_hop_neighbors_only() {
        let users = tbl("users", vec![col("id", "int4", false, true)], vec![]);
        let orders = tbl(
            "orders",
            vec![
                col("id", "int4", false, true),
                col("user_id", "int4", false, false),
            ],
            vec![fk(&["user_id"], "users", &["id"])],
        );
        let order_items = tbl(
            "order_items",
            vec![
                col("id", "int4", false, true),
                col("order_id", "int4", false, false),
            ],
            vec![fk(&["order_id"], "orders", &["id"])],
        );
        let shipments = tbl(
            "shipments",
            vec![
                col("id", "int4", false, true),
                col("item_id", "int4", false, false),
            ],
            vec![fk(&["item_id"], "order_items", &["id"])],
        );

        let graph = build_er_graph(
            EngineKind::Sqlite,
            "main",
            &[users, orders, order_items, shipments],
            None,
        );
        let focused = focus_subgraph(&graph, "orders");
        let expected: HashSet<String> = ["users", "orders", "order_items"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(focused, expected);
    }
}
