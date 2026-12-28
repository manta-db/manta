//! Interactive Entity-Relationship (ER) Diagram view: Option B full-bleed dotted canvas
//! with 36px toolbar, live card dragging & persisted layout, Crow's Foot curves, inline search,
//! pinned Focus mode, 260px collapsible Right Inspector, and atomic SVG/PNG/Mermaid export.

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, tooltip_sized};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use manta_app::ui::menu::{DropdownMenuExt as _, Menu, MenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Theme};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::er::export::{ErExportOptions, render_mermaid, render_png, render_svg};
use manta_app::er::layout::{
    AUTO_FIT_MIN, CANVAS_PAD, CardRect, ErLayout, LayoutMetrics, ZOOM_MAX, ZOOM_MIN,
    compute_layout, fit_zoom, focus_subgraph, merge_saved_positions,
};
use manta_app::er::model::{
    Cardinality, DetailLevel, ErGraph, ErRelation, ErTable, ExternalFk, build_er_graph,
    collect_available_schemas, resolve_schema_filter,
};
use manta_app::er::routing::{
    PathSegment, Pt, RoutedEdge, bounds_intersect, hit_test_edge, route_edges,
    update_edges_for_table,
};
use manta_app::er::store::{ErLayoutHandle, ErLayoutPrefs, er_layout_key};
use manta_app::er::{FOOTER_H, HEADER_H, ROW_H};
use manta_app::explain::layout::{WheelDelta, is_click, wheel_zoom_steps};
use manta_app::grid::object_ref;
use manta_app::ui::chrome::{
    TypeStyleExt, partition_toolbar_actions, segmented_switch, sub_strip_frame,
};
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, composite, ghost_button, icon_button, primary_button,
};
use manta_app::ui::shortcuts::{CloseOverlay, ER_DIAGRAM, RefreshErDiagram};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, palette, save_ui_prefs, with_alpha,
};
use manta_app::ui::tokens::{ER_CLUSTER_SWATCHES, Palette, TypeRole, highlight_swatch_rgb};
use manta_core::connection::EngineKind;
use manta_core::driver::{IndexInfo, ObjectSchema};
use tokio::task::AbortHandle;

use crate::views::data_grid::width_probe;
use crate::views::er_diagram::helpers::*;

#[cfg_attr(not(test), allow(dead_code))]
const INSPECTOR_W: f32 = 260.0;
const ZOOM_STEP: f32 = 0.1;
const DOT_GRID_STEP: f32 = 24.0;
const DOT_MIN_SCREEN_STEP: f32 = 22.0;
const DOT_HIDE_BELOW_ZOOM: f32 = 0.45;
const DOT_SIZE: f32 = 1.5;
const CULL_MARGIN_PX: f32 = 280.0;
const CULL_REBUILD_THRESHOLD_PX: f32 = 96.0;
const LOD_COMPACT_ZOOM: f32 = 0.30;
const DIM_OPACITY: f32 = 0.42;
const TOAST_AUTO_DISMISS: Duration = Duration::from_secs(5);
const SMALL_SCHEMA_ISOLATED_THRESHOLD: usize = 40;

const REFRESH_TOOLTIP: &str = if cfg!(target_os = "macos") {
    mark("Refresh schema (Cmd+R)")
} else {
    mark("Refresh schema (Ctrl+R)")
};

/// Events emitted by [`ErDiagramView`] to its host pane (`Shell`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErDiagramEvent {
    OpenTable(String),
    OpenStructure(String),
    RefreshRequested,
    SchemaChanged(Option<String>),
    ToggleInspector,
    InspectorChanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ErSelection {
    Table(String),
    Relation(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingPan {
    table_id: String,
    deduct_inspector_w: bool,
}

enum DragMode {
    Pan {
        start_mouse: Point<Pixels>,
        start_offset: Point<Pixels>,
    },
    MoveCard {
        table_id: String,
        start_mouse: Point<Pixels>,
        orig_pos: (f32, f32),
        moved: bool,
    },
}

#[derive(Debug, Clone)]
enum ErToast {
    Exported { path: PathBuf, label: String },
    Copied(String),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormatKind {
    Png,
    Svg,
}

impl ExportFormatKind {
    fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Svg => "svg",
        }
    }

    fn done_label(self) -> &'static str {
        match self {
            Self::Png => tr("Exported PNG (2x)"),
            Self::Svg => tr("Exported SVG"),
        }
    }
}

/// Interactive GPUI ER Diagram tab view.
pub struct ErDiagramView {
    connection_id: String,
    database: String,
    engine: EngineKind,
    schema_filter: Option<String>,
    available_schemas: Vec<String>,
    objects: Arc<Vec<ObjectSchema>>,
    layouts: ErLayoutHandle,
    runtime: tokio::runtime::Handle,

    graph: ErGraph,
    layout: ErLayout,
    pre_focus_positions: HashMap<String, [f32; 2]>,
    routed_edges: Arc<Vec<RoutedEdge>>,
    view_origin: (f32, f32),

    selected: Option<ErSelection>,
    focus_anchor: Option<String>,
    detail_level: DetailLevel,
    show_isolated: bool,
    persisted_show_isolated: bool,
    cluster_colors: bool,

    zoom: f32,
    scroll: ScrollHandle,
    viewport: Rc<Cell<(f32, f32)>>,
    viewport_origin: Rc<Cell<(f32, f32)>>,
    content_origin: Rc<Cell<(f32, f32)>>,
    last_cull_scroll: Cell<(f32, f32)>,
    scroll_cull_pending: bool,
    auto_fit: bool,
    pending_pan_to: Option<PendingPan>,
    wheel_carry: f32,
    drag_mode: Option<DragMode>,

    search_input: Entity<InputState>,
    search_matches: Vec<String>,
    search_cursor: usize,
    /// The find strip is open (it also shows while a query is typed).
    search_open: bool,

    focus: FocusHandle,
    inspector_open: bool,
    toolbar_width: Rc<Cell<Pixels>>,
    toast: Option<ErToast>,
    toast_gen: u64,
    toast_timer: Option<Task<()>>,
    export_prompt: Option<Task<()>>,
    export_job: Option<AbortHandle>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ErDiagramEvent> for ErDiagramView {}

impl Focusable for ErDiagramView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Drop for ErDiagramView {
    fn drop(&mut self) {
        if let Some(job) = self.export_job.take() {
            job.abort();
        }
    }
}

impl ErDiagramView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        connection_id: String,
        database: String,
        engine: EngineKind,
        schema_filter: Option<String>,
        objects: Arc<Vec<ObjectSchema>>,
        layouts: ErLayoutHandle,
        runtime: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let available_schemas = collect_available_schemas(&objects);
        let schema_filter = resolve_schema_filter(engine, schema_filter, &available_schemas);
        let graph = build_er_graph(engine, &database, &objects, schema_filter.as_deref());

        let key = er_layout_key(&connection_id, &database, schema_filter.as_deref());
        let (prefs, persisted_show_isolated) = load_initial_prefs(&layouts, &key, &graph);

        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find table…")));
        let subscriptions = vec![cx.subscribe_in(
            &search_input,
            window,
            |this: &mut Self, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => this.on_search_change(cx),
                InputEvent::PressEnter { shift, .. } => this.on_search_enter(*shift, cx),
                _ => {}
            },
        )];

        let mut view = Self {
            connection_id,
            database,
            engine,
            schema_filter,
            available_schemas,
            objects,
            layouts,
            runtime,
            graph,
            layout: ErLayout::default(),
            pre_focus_positions: HashMap::new(),
            routed_edges: Arc::new(Vec::new()),
            view_origin: (0.0, 0.0),
            selected: None,
            focus_anchor: None,
            detail_level: prefs.detail_level,
            show_isolated: persisted_show_isolated,
            persisted_show_isolated,
            cluster_colors: prefs.cluster_colors,
            zoom: 1.0,
            scroll: ScrollHandle::new(),
            viewport: Rc::default(),
            viewport_origin: Rc::default(),
            content_origin: Rc::default(),
            last_cull_scroll: Cell::new((0.0, 0.0)),
            scroll_cull_pending: false,
            auto_fit: true,
            pending_pan_to: None,
            wheel_carry: 0.0,
            drag_mode: None,
            search_input,
            search_matches: Vec::new(),
            search_cursor: 0,
            focus: cx.focus_handle(),
            inspector_open: false,
            toolbar_width: Rc::default(),
            search_open: false,
            toast: None,
            toast_gen: 0,
            toast_timer: None,
            export_prompt: None,
            export_job: None,
            _subscriptions: subscriptions,
        };
        view.rebuild_layout(cx);
        view
    }

    /// Replaces the introspected schema objects (e.g. after Refresh or DDL edit) while
    /// preserving custom dragged table positions and placing newly added tables cleanly.
    pub fn set_schema_objects(&mut self, objects: Arc<Vec<ObjectSchema>>, cx: &mut Context<Self>) {
        self.clear_transient_motion();
        let was_empty = self.graph.tables.is_empty();
        self.objects = objects;
        self.available_schemas = collect_available_schemas(&self.objects);

        let prev_schema = self.schema_filter.clone();
        self.schema_filter = resolve_schema_filter(
            self.engine,
            self.schema_filter.take(),
            &self.available_schemas,
        );
        let schema_changed = prev_schema != self.schema_filter;

        self.graph = build_er_graph(
            self.engine,
            &self.database,
            &self.objects,
            self.schema_filter.as_deref(),
        );

        if schema_changed {
            let key = self.layout_key();
            let (prefs, persisted_show_isolated) =
                load_initial_prefs(&self.layouts, &key, &self.graph);
            self.detail_level = prefs.detail_level;
            self.persisted_show_isolated = persisted_show_isolated;
            self.show_isolated = persisted_show_isolated;
            self.cluster_colors = prefs.cluster_colors;
            self.auto_fit = true;
            cx.emit(ErDiagramEvent::SchemaChanged(self.schema_filter.clone()));
        } else if was_empty && !self.graph.tables.is_empty() {
            let key = self.layout_key();
            if !self.layouts.store().layouts.contains_key(&key) {
                self.detail_level = default_detail_level_for(&self.graph);
                let default_iso = default_show_isolated_for(&self.graph);
                self.persisted_show_isolated = default_iso;
                self.show_isolated = default_iso;
            }
            self.auto_fit = true;
        }

        if let Some(sel) = &self.selected {
            let valid = match sel {
                ErSelection::Table(id) => self.graph.table(id).is_some(),
                ErSelection::Relation(id) => self.graph.relation(id).is_some(),
            };
            if !valid {
                self.selected = None;
            }
        }
        if let Some(anchor) = &self.focus_anchor
            && self.graph.table(anchor).is_none()
        {
            self.focus_anchor = None;
        }

        self.rebuild_layout(cx);
        self.refresh_search_matches(cx);
        cx.emit(ErDiagramEvent::InspectorChanged);
        cx.notify();
    }

    pub fn is_inspector_open(&self) -> bool {
        self.inspector_open
    }

    pub fn set_inspector_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.inspector_open != open {
            self.inspector_open = open;
            cx.notify();
        }
    }

    /// Returns the selected table or relation inspector element for `RightDock`.
    pub fn inspector_element(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        self.render_inspector(&entity.downgrade(), cx)
            .map(|el| el.into_any_element())
    }

    fn layout_key(&self) -> String {
        er_layout_key(
            &self.connection_id,
            &self.database,
            self.schema_filter.as_deref(),
        )
    }

    fn persist_prefs(&self, mutate: impl FnOnce(&mut ErLayoutPrefs)) {
        update_prefs_for_key(
            &self.layouts,
            &self.layout_key(),
            self.detail_level,
            self.persisted_show_isolated,
            self.cluster_colors,
            mutate,
        );
    }

    fn clear_transient_motion(&mut self) {
        self.drag_mode = None;
        self.pending_pan_to = None;
    }

    fn rebuild_layout(&mut self, cx: &App) {
        let ts = cx.text_system();
        let theme = Theme::global(cx);
        let mut header_font = font(theme.font_family.clone());
        header_font.weight = FontWeight::SEMIBOLD;
        let col_font = font(theme.font_family.clone());
        let type_font = font(theme.mono_font_family.clone());

        let metrics = LayoutMetrics {
            measure_header: &|s| text_width(ts, &header_font, 12.0, s),
            measure_col: &|s| text_width(ts, &col_font, 11.5, s),
            measure_type: &|s| text_width(ts, &type_font, 10.5, s),
        };

        let saved = self.layouts.get(&self.layout_key()).positions;
        let include_isolated = self.show_isolated || self.focus_anchor.is_some();
        let auto = compute_layout(&self.graph, self.detail_level, include_isolated, &metrics);
        let mut merged = merge_saved_positions(auto, &saved);

        self.pre_focus_positions = merged
            .cards
            .iter()
            .map(|(id, c)| (id.clone(), [c.x, c.y]))
            .collect();

        if let Some(anchor) = &self.focus_anchor {
            let keep = focus_subgraph(&self.graph, anchor);
            merged.cards.retain(|id, _| keep.contains(id));
            merged.recompute_bounds();
        }

        self.layout = merged;
        if self.layout.cards.is_empty() {
            self.viewport.set((0.0, 0.0));
        }
        self.routed_edges = Arc::new(route_edges(&self.graph, &self.layout, self.detail_level));
        self.view_origin = compute_view_origin(&self.layout, self.focus_anchor.is_some());

        if let Some(sel) = &self.selected {
            let visible = match sel {
                ErSelection::Table(id) => self.layout.card(id).is_some(),
                ErSelection::Relation(id) => self.routed_edges.iter().any(|e| &e.relation_id == id),
            };
            if !visible {
                self.selected = None;
            }
        }
    }

    fn content_bounds(&self) -> (f32, f32) {
        if self.layout.cards.is_empty() {
            return (0.0, 0.0);
        }
        let max_r = self
            .layout
            .cards
            .values()
            .map(CardRect::right)
            .fold(f32::NEG_INFINITY, f32::max);
        let max_b = self
            .layout
            .cards
            .values()
            .map(CardRect::bottom)
            .fold(f32::NEG_INFINITY, f32::max);
        (
            (max_r - self.view_origin.0 + CANVAS_PAD).max(1.0),
            (max_b - self.view_origin.1 + CANVAS_PAD).max(1.0),
        )
    }

    fn take_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        window.prevent_default();
    }

    fn select(&mut self, sel: Option<ErSelection>, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.selected != sel;
        self.selected = sel;
        self.take_focus(window, cx);
        if changed {
            cx.emit(ErDiagramEvent::InspectorChanged);
        }
        cx.notify();
    }

    fn center_on_table(
        &mut self,
        table_id: &str,
        inspector_opening: bool,
        cx: &mut Context<Self>,
    ) {
        if self.layout.card(table_id).is_none() {
            return;
        }
        let vp = self.viewport.get();
        let deduct_inspector_w = inspector_opening && vp.0 > 0.0 && vp.1 > 0.0;
        self.pending_pan_to = Some(PendingPan {
            table_id: table_id.to_string(),
            deduct_inspector_w,
        });
        self.apply_pending_pan();
        cx.notify();
    }

    fn apply_pending_pan(&mut self) {
        let Some(pending) = self.pending_pan_to.as_ref() else {
            return;
        };
        let viewport = self.viewport.get();
        if viewport.0 <= 0.0 || viewport.1 <= 0.0 {
            return;
        }
        let Some(card) = self.layout.card(&pending.table_id) else {
            self.pending_pan_to = None;
            return;
        };
        let effective_vp = effective_pan_viewport(viewport, pending.deduct_inspector_w);
        let (ox, oy) =
            compute_center_scroll_offset(card, self.view_origin, self.zoom, effective_vp);
        self.scroll.set_offset(point(px(ox), px(oy)));
        self.pending_pan_to = None;
    }

    fn apply_auto_fit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.cards.is_empty() {
            self.pending_pan_to = None;
            return;
        }
        let viewport = self.viewport.get();
        if should_schedule_next_frame(
            !self.layout.cards.is_empty(),
            self.auto_fit,
            self.pending_pan_to.is_some(),
            viewport,
        ) {
            cx.on_next_frame(window, |_, _, cx| cx.notify());
            return;
        }
        if self.auto_fit {
            self.auto_fit = false;
            let bounds = self.content_bounds();
            if bounds.0 > viewport.0 || bounds.1 > viewport.1 {
                let min_z = if self.focus_anchor.is_some() {
                    ZOOM_MIN
                } else {
                    AUTO_FIT_MIN
                };
                self.zoom = fit_zoom(bounds, viewport).max(min_z);
            } else {
                self.zoom = 1.0;
            }
            self.scroll.set_offset(point(px(0.0), px(0.0)));
        }
        if self.pending_pan_to.is_some() {
            self.apply_pending_pan();
        }
    }

    fn zoom_around_screen(&mut self, new_zoom: f32, anchor_screen: Option<Point<Pixels>>) {
        let old_zoom = self.zoom;
        let clamped = new_zoom.clamp(ZOOM_MIN, ZOOM_MAX);
        if (clamped - old_zoom).abs() < 1e-4 {
            return;
        }
        if let Some(anchor) = anchor_screen {
            let (co_x, co_y) = self.content_origin.get();
            let ratio = clamped / old_zoom;
            let dx = (anchor.x.as_f32() - co_x) * (ratio - 1.0);
            let dy = (anchor.y.as_f32() - co_y) * (ratio - 1.0);
            let cur = self.scroll.offset();
            self.scroll
                .set_offset(point(cur.x - px(dx), cur.y - px(dy)));
        }
        self.zoom = clamped;
    }

    fn viewport_center_screen(&self) -> Option<Point<Pixels>> {
        let (vw, vh) = self.viewport.get();
        if vw <= 0.0 || vh <= 0.0 {
            return None;
        }
        let (vo_x, vo_y) = self.viewport_origin.get();
        Some(point(px(vo_x + vw * 0.5), px(vo_y + vh * 0.5)))
    }

    fn zoom_by(&mut self, delta: f32, anchor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let target = if delta == 0.0 {
            1.0
        } else {
            step_er_zoom(self.zoom, delta)
        };
        let anchor = anchor.or_else(|| self.viewport_center_screen());
        self.zoom_around_screen(target, anchor);
        cx.notify();
    }

    fn fit(&mut self, cx: &mut Context<Self>) {
        let viewport = self.viewport.get();
        if viewport.0 > 0.0 && viewport.1 > 0.0 {
            let bounds = self.content_bounds();
            self.zoom = fit_zoom(bounds, viewport);
            self.scroll.set_offset(point(px(0.0), px(0.0)));
            cx.notify();
        }
    }

    fn switch_schema(&mut self, new_schema: String, cx: &mut Context<Self>) {
        if self.schema_filter.as_deref() == Some(new_schema.as_str()) {
            return;
        }
        self.clear_transient_motion();
        self.schema_filter = Some(new_schema);
        self.selected = None;
        self.focus_anchor = None;
        self.graph = build_er_graph(
            self.engine,
            &self.database,
            &self.objects,
            self.schema_filter.as_deref(),
        );
        let key = self.layout_key();
        let (prefs, persisted_show_isolated) = load_initial_prefs(&self.layouts, &key, &self.graph);
        self.detail_level = prefs.detail_level;
        self.persisted_show_isolated = persisted_show_isolated;
        self.show_isolated = persisted_show_isolated;
        self.cluster_colors = prefs.cluster_colors;
        self.auto_fit = true;
        self.scroll.set_offset(point(px(0.0), px(0.0)));

        self.rebuild_layout(cx);
        self.refresh_search_matches(cx);
        cx.emit(ErDiagramEvent::SchemaChanged(self.schema_filter.clone()));
        cx.emit(ErDiagramEvent::InspectorChanged);
        cx.notify();
    }

    fn set_detail_level(&mut self, detail: DetailLevel, cx: &mut Context<Self>) {
        if self.detail_level == detail {
            return;
        }
        self.clear_transient_motion();
        self.detail_level = detail;
        self.persist_prefs(|p| p.detail_level = detail);
        self.rebuild_layout(cx);
        cx.notify();
    }

    fn toggle_isolated(&mut self, cx: &mut Context<Self>) {
        self.clear_transient_motion();
        self.show_isolated = !self.show_isolated;
        self.persisted_show_isolated = self.show_isolated;
        let show = self.persisted_show_isolated;
        self.persist_prefs(|p| p.show_isolated = show);
        let had_selection = self.selected.is_some();
        self.rebuild_layout(cx);
        if had_selection && self.selected.is_none() {
            cx.emit(ErDiagramEvent::InspectorChanged);
        }
        cx.notify();
    }

    fn toggle_cluster_colors(&mut self, cx: &mut Context<Self>) {
        self.cluster_colors = !self.cluster_colors;
        let cc = self.cluster_colors;
        self.persist_prefs(|p| p.cluster_colors = cc);
        cx.emit(ErDiagramEvent::InspectorChanged);
        cx.notify();
    }

    fn reset_auto_layout(&mut self, cx: &mut Context<Self>) {
        self.clear_transient_motion();
        let key = self.layout_key();
        if self.layouts.store().layouts.contains_key(&key) {
            self.layouts.update(&key, |p| p.positions.clear());
        }
        self.rebuild_layout(cx);
        self.auto_fit = true;
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        cx.emit(ErDiagramEvent::InspectorChanged);
        cx.notify();
    }

    fn set_focus_anchor(&mut self, anchor: Option<String>, cx: &mut Context<Self>) {
        if self.focus_anchor == anchor {
            return;
        }
        self.clear_transient_motion();
        self.focus_anchor = anchor;
        self.rebuild_layout(cx);
        self.auto_fit = true;
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        cx.emit(ErDiagramEvent::InspectorChanged);
        cx.notify();
    }

    fn toggle_toolbar_focus(&mut self, cx: &mut Context<Self>) {
        if self.focus_anchor.is_some() {
            self.set_focus_anchor(None, cx);
        } else if let Some(ErSelection::Table(table_id)) = &self.selected {
            self.set_focus_anchor(Some(table_id.clone()), cx);
        }
    }

    fn on_search_change(&mut self, cx: &mut Context<Self>) {
        self.refresh_search_matches(cx);
        cx.notify();
    }

    fn refresh_search_matches(&mut self, cx: &App) {
        let query = self.search_input.read(cx).value().to_string();
        self.search_matches = compute_search_matches(&self.graph, &query);
        if self.search_matches.is_empty() || self.search_cursor >= self.search_matches.len() {
            self.search_cursor = 0;
        }
    }

    fn on_search_enter(&mut self, shift: bool, cx: &mut Context<Self>) {
        if self.search_matches.is_empty() {
            return;
        }
        let len = self.search_matches.len();
        let current = &self.search_matches[self.search_cursor];
        let already_selected =
            matches!(&self.selected, Some(ErSelection::Table(id)) if id == current);
        if already_selected {
            self.search_cursor = if shift {
                (self.search_cursor + len - 1) % len
            } else {
                (self.search_cursor + 1) % len
            };
        } else if shift {
            self.search_cursor = len - 1;
        }

        let target_id = self.search_matches[self.search_cursor].clone();
        self.navigate_to_search_match(target_id, cx);
    }

    fn navigate_to_search_match(&mut self, table_id: String, cx: &mut Context<Self>) {
        self.drag_mode = None;
        let mut need_rebuild = false;
        if let Some(table) = self.graph.table(&table_id)
            && table.isolated
            && !self.show_isolated
        {
            // Temporarily reveal isolated tables without overwriting persisted prefs.
            self.show_isolated = true;
            need_rebuild = true;
        }
        if let Some(anchor) = &self.focus_anchor
            && !focus_subgraph(&self.graph, anchor).contains(&table_id)
        {
            self.focus_anchor = None;
            need_rebuild = true;
        }
        if need_rebuild {
            self.rebuild_layout(cx);
        }
        self.selected = Some(ErSelection::Table(table_id.clone()));
        self.center_on_table(&table_id, false, cx);
        cx.emit(ErDiagramEvent::InspectorChanged);
    }

    fn navigate_to_table(&mut self, table_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.card(&table_id).is_none() {
            return;
        }
        self.selected = Some(ErSelection::Table(table_id.clone()));
        self.take_focus(window, cx);
        self.center_on_table(&table_id, false, cx);
        cx.emit(ErDiagramEvent::InspectorChanged);
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.search_matches.clear();
        self.search_cursor = 0;
        self.search_open = false;
        cx.notify();
    }

    fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_input.focus_handle(cx).is_focused(window) {
            self.clear_search(window, cx);
            self.focus.focus(window, cx);
            return;
        }
        if self.selected.is_some() {
            self.selected = None;
            cx.emit(ErDiagramEvent::InspectorChanged);
            cx.notify();
            return;
        }
        if self.focus_anchor.is_some() {
            self.set_focus_anchor(None, cx);
            return;
        }
        if !self.search_input.read(cx).value().is_empty() {
            self.clear_search(window, cx);
            return;
        }
        if self.search_open {
            self.search_open = false;
            cx.notify();
            return;
        }
        cx.propagate();
    }

    fn finish_card_drag(&mut self, table_id: &str, cx: &mut Context<Self>) {
        let Some(card) = self.layout.card(table_id).cloned() else {
            return;
        };
        let key = self.layout_key();
        let pre_focus = &mut self.pre_focus_positions;
        update_prefs_for_key(
            &self.layouts,
            &key,
            self.detail_level,
            self.persisted_show_isolated,
            self.cluster_colors,
            |p| {
                commit_card_drag_positions(pre_focus, &mut p.positions, table_id, [card.x, card.y]);
            },
        );
        self.layout.recompute_bounds();
        let old_origin = self.view_origin;
        let new_origin = compute_view_origin(&self.layout, self.focus_anchor.is_some());
        if (new_origin.0 - old_origin.0).abs() > 1e-3 || (new_origin.1 - old_origin.1).abs() > 1e-3
        {
            let cur = self.scroll.offset();
            self.scroll.set_offset(point(
                cur.x + px((new_origin.0 - old_origin.0) * self.zoom),
                cur.y + px((new_origin.1 - old_origin.1) * self.zoom),
            ));
            self.view_origin = new_origin;
        }
        cx.notify();
    }

    fn handle_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(mode) = self.drag_mode.take() else {
            return;
        };
        match mode {
            DragMode::Pan {
                start_mouse,
                start_offset,
            } => {
                if event.pressed_button == Some(MouseButton::Left) {
                    self.scroll
                        .set_offset(start_offset + (event.position - start_mouse));
                    self.drag_mode = Some(DragMode::Pan {
                        start_mouse,
                        start_offset,
                    });
                }
                cx.notify();
            }
            DragMode::MoveCard {
                table_id,
                start_mouse,
                orig_pos,
                mut moved,
            } => {
                if event.pressed_button != Some(MouseButton::Left) {
                    if moved {
                        self.finish_card_drag(&table_id, cx);
                    }
                    return;
                }
                if !moved
                    && !is_click(
                        (start_mouse.x.as_f32(), start_mouse.y.as_f32()),
                        (event.position.x.as_f32(), event.position.y.as_f32()),
                    )
                {
                    moved = true;
                }
                if moved {
                    let dx = (event.position.x.as_f32() - start_mouse.x.as_f32()) / self.zoom;
                    let dy = (event.position.y.as_f32() - start_mouse.y.as_f32()) / self.zoom;
                    if let Some(card) = self.layout.card_mut(&table_id) {
                        card.x = orig_pos.0 + dx;
                        card.y = orig_pos.1 + dy;
                    }
                    update_edges_for_table(
                        Arc::make_mut(&mut self.routed_edges).as_mut_slice(),
                        &self.graph,
                        &self.layout,
                        self.detail_level,
                        &table_id,
                    );
                    cx.notify();
                }
                self.drag_mode = Some(DragMode::MoveCard {
                    table_id,
                    start_mouse,
                    orig_pos,
                    moved,
                });
            }
        }
    }

    fn handle_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mode) = self.drag_mode.take() else {
            return;
        };
        let at = |pt: Point<Pixels>| (pt.x.as_f32(), pt.y.as_f32());
        match mode {
            DragMode::Pan { start_mouse, .. } => {
                if !is_click(at(start_mouse), at(event.position)) {
                    cx.notify();
                    return;
                }
                let world_pt = screen_to_world(
                    at(event.position),
                    self.content_origin.get(),
                    self.view_origin,
                    self.zoom,
                );
                let hit = hit_test_edge(&self.routed_edges, world_pt, 8.0 / self.zoom);
                self.select(hit.map(ErSelection::Relation), window, cx);
            }
            DragMode::MoveCard {
                table_id,
                start_mouse,
                moved,
                ..
            } => {
                if !moved && is_click(at(start_mouse), at(event.position)) {
                    self.select(Some(ErSelection::Table(table_id)), window, cx);
                } else {
                    self.finish_card_drag(&table_id, cx);
                }
            }
        }
    }

    fn start_export(
        &mut self,
        format: ExportFormatKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.layout.cards.is_empty() || self.export_prompt.is_some() || self.export_job.is_some()
        {
            return;
        }
        let dir = current_ui_prefs(cx)
            .export_dir
            .filter(|dir| dir.is_dir())
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let suggested =
            suggested_export_name(&self.database, self.schema_filter.as_deref(), format.ext());
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));

        self.export_prompt = Some(cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await;
            this.update_in(cx, |this, _, cx| {
                this.export_prompt = None;
                match picked {
                    Ok(Ok(Some(path))) => this.run_export_to_path(format, path, cx),
                    Ok(Err(err)) => {
                        this.show_toast(
                            ErToast::Error(trf!("Could not open save dialog: {err}", err = err)),
                            cx,
                        );
                    }
                    Ok(Ok(None)) | Err(_) => {}
                }
            })
            .ok();
        }));
    }

    fn run_export_to_path(
        &mut self,
        format: ExportFormatKind,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        save_ui_prefs(cx, |p| p.export_dir = path.parent().map(Path::to_path_buf));
        let graph = self.graph.clone();
        let layout = self.layout.clone();
        let edges = self.routed_edges.clone();
        let active_palette = palette(cx);
        let opts = ErExportOptions {
            detail_level: self.detail_level,
            cluster_colors: self.cluster_colors,
        };
        let out_path = path.clone();

        let job = self.runtime.spawn_blocking(move || -> Result<(), String> {
            let svg = render_svg(&graph, &layout, &edges, &active_palette, &opts);
            let bytes = match format {
                ExportFormatKind::Svg => svg.into_bytes(),
                ExportFormatKind::Png => render_png(&svg)?,
            };
            atomic_write_bytes(&out_path, &bytes)
                .map_err(|e| trf!("Failed to write {path}: {err}", path = out_path.display(), err = e))
        });
        let job_id = job.id();
        self.export_job = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Export task failed: {err}", err = e)),
            };
            this.update(cx, |this, cx| {
                if this.export_job.as_ref().map(AbortHandle::id) == Some(job_id) {
                    this.export_job = None;
                }
                match result {
                    Ok(()) => this.show_toast(
                        ErToast::Exported {
                            path,
                            label: format.done_label().to_string(),
                        },
                        cx,
                    ),
                    Err(err) => this.show_toast(ErToast::Error(err), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    fn copy_mermaid(&mut self, cx: &mut Context<Self>) {
        if self.layout.cards.is_empty() {
            return;
        }
        let visible: HashSet<String> = self.layout.cards.keys().cloned().collect();
        let mermaid = render_mermaid(&self.graph, Some(&visible), self.detail_level);
        cx.write_to_clipboard(ClipboardItem::new_string(mermaid));
        self.show_toast(ErToast::Copied(tr("Copied Mermaid diagram").into()), cx);
    }

    fn show_toast(&mut self, toast: ErToast, cx: &mut Context<Self>) {
        let sticky = matches!(toast, ErToast::Error(_));
        self.toast_gen = self.toast_gen.wrapping_add(1);
        let toast_id = self.toast_gen;
        self.toast = Some(toast);
        self.toast_timer = if sticky {
            None
        } else {
            Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TOAST_AUTO_DISMISS).await;
                this.update(cx, |this, cx| {
                    if this.toast_gen == toast_id {
                        this.toast = None;
                        this.toast_timer = None;
                        cx.notify();
                    }
                })
                .ok();
            }))
        };
        cx.notify();
    }

    fn dismiss_toast(&mut self, cx: &mut Context<Self>) {
        self.toast_gen = self.toast_gen.wrapping_add(1);
        self.toast = None;
        self.toast_timer = None;
        cx.notify();
    }

    /// The diagram's controls for its pane header: the detail switch, Focus, Isolated, Cluster
    /// Tinting, Auto-layout, Refresh, Inspector, Export and `⋯`. Whatever the pane is too narrow
    /// for folds into `⋯`, which also holds Find Table, the schema picker and the FK note.
    pub fn header_controls(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let isolated_count = self.graph.tables.iter().filter(|t| t.isolated).count();
        let has_no_fks = !self.graph.tables.is_empty() && self.graph.relations.is_empty();
        let can_focus =
            self.focus_anchor.is_some() || matches!(self.selected, Some(ErSelection::Table(_)));
        let focus_active = self.focus_anchor.is_some();
        let (focus_fg, focus_bg, focus_border) = focus_pill_colors(&p);

        let measured = f32::from(self.toolbar_width.get());
        let pane_px = if measured > 0.0 { measured } else { 800.0 };
        let (inline, overflow) = er_header_partition(pane_px, isolated_count > 0);
        let is_inline = |kind: ErHeaderControl| inline.contains(&kind);
        let is_overflow = |kind: ErHeaderControl| overflow.contains(&kind);
        let overflow_detail = is_overflow(ErHeaderControl::DetailLevel);
        let overflow_focus = is_overflow(ErHeaderControl::Focus);
        let overflow_isolated = is_overflow(ErHeaderControl::Isolated);
        let overflow_cluster = is_overflow(ErHeaderControl::ClusterColors);
        let overflow_auto_layout = is_overflow(ErHeaderControl::AutoLayout);
        let overflow_export = is_overflow(ErHeaderControl::Export);
        let overflow_refresh = is_overflow(ErHeaderControl::Refresh);
        let overflow_inspector = is_overflow(ErHeaderControl::Inspector);
        let inspector_open = self.inspector_open;
        let schema_choices = self.available_schemas.clone();
        let schema_dropdown =
            should_show_schema_dropdown(&self.available_schemas, self.schema_filter.as_deref());
        let schema_current = self
            .schema_filter
            .clone()
            .or_else(|| self.available_schemas.first().cloned())
            .unwrap_or_default();
        let schema_label = schema_badge_label(
            &self.database,
            &self.available_schemas,
            self.schema_filter.as_deref(),
        );

        let detail_seg = {
            let seg = |id: &'static str, label: &'static str, level: DetailLevel| {
                MantaButton::new(id)
                    .label(label)
                    .ghost()
                    .size(ButtonSize::Compact)
                    .selected(self.detail_level == level)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_detail_level(level, cx);
                    }))
            };
            segmented_switch(
                &p,
                [
                    seg("er-detail-all", tr("All cols"), DetailLevel::AllColumns),
                    seg("er-detail-keys", tr("Keys"), DetailLevel::KeysOnly),
                ],
            )
        };

        let cards_empty = self.layout.cards.is_empty();
        let detail_level = self.detail_level;
        let show_isolated = self.show_isolated;
        let cluster_colors = self.cluster_colors;

        let weak_export = cx.entity().downgrade();
        let export_menu = ghost_button("er-export-menu", tr("Export ▾"), Some(IconName::Download))
            .flex_none()
            .disabled(cards_empty)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                build_er_export_menu(menu, &weak_export)
            });

        let weak_more = cx.entity().downgrade();
        let more_menu = icon_button("er-more-actions", IconName::Ellipsis, tr("More actions"))
            .size(ButtonSize::IconSm)
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                let w_find = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Find Table…"))
                        .icon(IconName::Search)
                        .on_click(move |_, window, cx| {
                            w_find
                                .update(cx, |this, cx| {
                                    this.search_open = true;
                                    cx.notify();
                                    cx.on_next_frame(window, |this, window, cx| {
                                        this.search_input.focus_handle(cx).focus(window, cx)
                                    });
                                })
                                .ok();
                        }),
                );
                if schema_dropdown {
                    let w_schema = weak_more.clone();
                    let choices = schema_choices.clone();
                    let current = schema_current.clone();
                    menu = menu.submenu(trf!("Schema: {schema}", schema = current), window, cx, move |mut sub, _, _| {
                        for schema in &choices {
                            let s = schema.clone();
                            let w = w_schema.clone();
                            sub = sub.item(
                                MenuItem::new(schema.clone())
                                    .checked(*schema == current)
                                    .on_click(move |_, _, cx| {
                                        w.update(cx, |this, cx| this.switch_schema(s.clone(), cx))
                                            .ok();
                                    }),
                            );
                        }
                        sub
                    });
                } else {
                    menu = menu.item(
                        MenuItem::new(schema_label.clone())
                            .icon(IconName::Database)
                            .disabled(true),
                    );
                }
                if has_no_fks {
                    menu = menu.item(MenuItem::new(tr("No foreign keys defined")).disabled(true));
                }
                menu = menu.separator();
                let mut added_group = false;
                if overflow_detail {
                    let w_all = weak_more.clone();
                    let w_keys = weak_more.clone();
                    menu = menu
                        .item(
                            MenuItem::new(tr("Detail: All columns"))
                                .checked(detail_level == DetailLevel::AllColumns)
                                .on_click(move |_, _, cx| {
                                    w_all
                                        .update(cx, |this, cx| {
                                            this.set_detail_level(DetailLevel::AllColumns, cx)
                                        })
                                        .ok();
                                }),
                        )
                        .item(
                            MenuItem::new(tr("Detail: Keys only"))
                                .checked(detail_level == DetailLevel::KeysOnly)
                                .on_click(move |_, _, cx| {
                                    w_keys
                                        .update(cx, |this, cx| {
                                            this.set_detail_level(DetailLevel::KeysOnly, cx)
                                        })
                                        .ok();
                                }),
                        );
                    added_group = true;
                }
                let has_view_toggles = overflow_focus || overflow_isolated || overflow_cluster;
                if added_group && has_view_toggles {
                    menu = menu.separator();
                }
                if overflow_focus {
                    let w_focus = weak_more.clone();
                    let focus_label = if focus_active {
                        tr("Exit Focus Mode")
                    } else {
                        tr("Focus Neighborhood")
                    };
                    menu = menu.item(
                        MenuItem::new(focus_label)
                            .icon(IconName::Focus)
                            .checked(focus_active)
                            .disabled(!can_focus)
                            .on_click(move |_, _, cx| {
                                w_focus
                                    .update(cx, |this, cx| this.toggle_toolbar_focus(cx))
                                    .ok();
                            }),
                    );
                    added_group = true;
                }
                if overflow_isolated {
                    let w_iso = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(trf!("Show Isolated ({count})", count = isolated_count))
                            .checked(show_isolated)
                            .on_click(move |_, _, cx| {
                                w_iso.update(cx, |this, cx| this.toggle_isolated(cx)).ok();
                            }),
                    );
                    added_group = true;
                }
                if overflow_cluster {
                    let w_cluster = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Cluster Tinting"))
                            .icon(IconName::Palette)
                            .checked(cluster_colors)
                            .on_click(move |_, _, cx| {
                                w_cluster
                                    .update(cx, |this, cx| this.toggle_cluster_colors(cx))
                                    .ok();
                            }),
                    );
                    added_group = true;
                }
                if overflow_refresh || overflow_inspector {
                    if added_group {
                        menu = menu.separator();
                    }
                    if overflow_refresh {
                        let w = weak_more.clone();
                        menu = menu.item(
                            MenuItem::new(tr("Refresh"))
                                .icon(IconName::RefreshCw)
                                .on_click(move |_, _, cx| {
                                    w.update(cx, |_, cx| {
                                        cx.emit(ErDiagramEvent::RefreshRequested)
                                    })
                                    .ok();
                                }),
                        );
                    }
                    if overflow_inspector {
                        let w = weak_more.clone();
                        menu = menu.item(
                            MenuItem::new(tr("Inspector"))
                                .icon(IconName::PanelRight)
                                .checked(inspector_open)
                                .on_click(move |_, _, cx| {
                                    w.update(cx, |_, cx| {
                                        cx.emit(ErDiagramEvent::ToggleInspector)
                                    })
                                    .ok();
                                }),
                        );
                    }
                    added_group = true;
                }
                let has_actions = overflow_auto_layout || overflow_export;
                if added_group && has_actions {
                    menu = menu.separator();
                }
                if overflow_auto_layout {
                    let w_layout = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new("Auto-layout")
                            .icon(IconName::LayoutGrid)
                            .disabled(cards_empty)
                            .on_click(move |_, _, cx| {
                                w_layout
                                    .update(cx, |this, cx| this.reset_auto_layout(cx))
                                    .ok();
                            }),
                    );
                }
                if overflow_export {
                    if cards_empty {
                        menu = menu.item(
                            MenuItem::new(tr("Export"))
                                .icon(IconName::Download)
                                .disabled(true),
                        );
                    } else {
                        let w_exp = weak_more.clone();
                        menu = menu.submenu(tr("Export"), window, cx, move |sub, _, _| {
                            build_er_export_menu(sub, &w_exp)
                        });
                    }
                }
                menu
            });

        // Not shrinkable: the header's controls box is right-aligned, so any overflow spills off
        // its left and `⋯` (last) stays visible.
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .when(is_inline(ErHeaderControl::DetailLevel), |d| d.child(detail_seg))
            .when(isolated_count > 0 && is_inline(ErHeaderControl::Isolated), |d| {
                let active = self.show_isolated;
                d.child(
                    div()
                        .id("er-isolated-toggle")
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py(px(2.5))
                        .corner_md()
                        .border_1()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .when(active, |b| {
                            b.bg(rgb(p.selected))
                                .border_color(rgb(p.popover_border))
                                .text_color(rgb(p.text))
                        })
                        .when(!active, |b| {
                            b.bg(rgb(p.bg))
                                .border_color(rgb(p.border))
                                .text_color(rgb(p.muted))
                                .hover(|s| s.text_color(rgb(p.text)))
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.toggle_isolated(cx);
                        }))
                        .child(trf!("Isolated ({count})", count = isolated_count)),
                )
            })
            .when(is_inline(ErHeaderControl::Focus), |d| {
                d.child(
                    div()
                        .id("er-focus-toggle")
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .px_1p5()
                        .py(px(2.5))
                        .corner_md()
                        .border_1()
                        .whitespace_nowrap()
                        .when(focus_active, |d| {
                            d.bg(rgb(focus_bg))
                                .border_color(rgb(focus_border))
                                .text_color(rgb(focus_fg))
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .when(!focus_active && can_focus, |d| {
                            d.bg(rgb(p.bg))
                                .border_color(rgb(p.border))
                                .text_color(rgb(p.text))
                                .hover(|s| s.bg(rgb(p.hover)))
                        })
                        .when(!focus_active && !can_focus, |d| {
                            d.bg(rgb(p.bg))
                                .border_color(rgb(p.border))
                                .text_color(rgb(p.muted))
                                .opacity(0.6)
                        })
                        .when(can_focus, |d| {
                            d.cursor_pointer()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.toggle_toolbar_focus(cx);
                                }))
                        })
                        .tooltip(move |window, cx| {
                            let msg = if focus_active {
                                tr("Exit Focus mode")
                            } else if can_focus {
                                tr("Pin view to selected table + 1-hop neighbors")
                            } else {
                                tr("Select a table to focus its 1-hop neighborhood")
                            };
                            tooltip_sized(Tooltip::new(msg)).build(window, cx)
                        })
                        .child(Icon::new(IconName::Focus).size(px(12.)))
                        .child(tr("Focus")),
                )
            })
            .when(is_inline(ErHeaderControl::ClusterColors), |d| {
                d.child(
                    icon_button(
                        "er-cluster-colors",
                        IconName::Palette,
                        if self.cluster_colors {
                            tr("Cluster tinting: On")
                        } else {
                            tr("Cluster tinting: Off")
                        },
                    )
                    .size(ButtonSize::IconSm)
                    .flex_none()
                    .selected(self.cluster_colors)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_cluster_colors(cx);
                    })),
                )
            })
            .when(is_inline(ErHeaderControl::AutoLayout), |d| {
                d.child(
                    ghost_button("er-auto-layout", tr("Auto-layout"), Some(IconName::LayoutGrid))
                        .flex_none()
                        .disabled(cards_empty)
                        .tooltip(tr("Reset custom positions and recompute layout"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.reset_auto_layout(cx);
                        })),
                )
            })
            .when(is_inline(ErHeaderControl::Refresh), |d| {
                d.child(
                    icon_button("er-refresh", IconName::RefreshCw, tr(REFRESH_TOOLTIP))
                        .size(ButtonSize::IconSm)
                        .flex_none()
                        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.emit(ErDiagramEvent::RefreshRequested);
                        })),
                )
            })
            .when(is_inline(ErHeaderControl::Inspector), |d| {
                d.child(
                    icon_button("er-toggle-inspector", IconName::PanelRight, tr("Toggle Inspector"))
                        .size(ButtonSize::IconSm)
                        .flex_none()
                        .selected(self.inspector_open)
                        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.emit(ErDiagramEvent::ToggleInspector);
                        })),
                )
            })
            .when(is_inline(ErHeaderControl::Export), |d| d.child(export_menu))
            .child(more_menu)
            .into_any_element()
    }

    /// The find strip under the header: shown while searching or after Find Table is chosen.
    fn render_search_strip(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let mono = mono_font(cx);
        let has_search = !self.search_input.read(cx).value().trim().is_empty();
        if !has_search && !self.search_open {
            return None;
        }
        let search_suffix = has_search.then(|| {
            let count_text = if self.search_matches.is_empty() {
                "0/0".to_string()
            } else {
                format!("{}/{}", self.search_cursor + 1, self.search_matches.len())
            };
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .font_family(mono)
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child(count_text),
                )
                .child(
                    div()
                        .id("er-search-clear")
                        .cursor_pointer()
                        .text_color(rgb(p.muted))
                        .hover(|s| s.text_color(rgb(p.text)))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.clear_search(window, cx);
                        }))
                        .child(Icon::new(IconName::X).size(px(11.))),
                )
        });

        Some(
            sub_strip_frame(p).child(
                div().w(px(220.)).min_w(px(96.)).child(
                    Input::new(&self.search_input)
                        .manta_input(InputSize::Regular)
                        .prefix(
                            Icon::new(IconName::Search)
                                .size(px(12.))
                                .text_color(rgb(p.muted)),
                        )
                        .when_some(search_suffix, |inp, sfx| inp.suffix(sfx)),
                ),
            ),
        )
    }

    fn render_dot_canvas(&self, p: &Palette) -> impl IntoElement {
        let z = self.zoom;
        let view_origin = self.view_origin;
        let bg = rgb(p.bg);
        let dot_color = rgb(composite(p.muted, 0.22, p.bg));
        let scroll_offset = self.scroll.offset();
        let viewport = self.viewport.clone();
        let viewport_origin = self.viewport_origin.clone();

        canvas(
            move |bounds, _, _| {
                viewport.set((bounds.size.width.as_f32(), bounds.size.height.as_f32()));
                viewport_origin.set((bounds.origin.x.as_f32(), bounds.origin.y.as_f32()));
            },
            move |bounds, (), window, _| {
                window.paint_quad(fill(bounds, bg));
                if z < DOT_HIDE_BELOW_ZOOM {
                    return;
                }
                let mut step = DOT_GRID_STEP * z;
                while step < DOT_MIN_SCREEN_STEP {
                    step *= 2.0;
                }
                let world_zero_x =
                    bounds.origin.x.as_f32() + scroll_offset.x.as_f32() - view_origin.0 * z;
                let world_zero_y =
                    bounds.origin.y.as_f32() + scroll_offset.y.as_f32() - view_origin.1 * z;
                let kx_min = ((bounds.left().as_f32() - world_zero_x) / step).floor() as i32;
                let kx_max = ((bounds.right().as_f32() - world_zero_x) / step).ceil() as i32;
                let ky_min = ((bounds.top().as_f32() - world_zero_y) / step).floor() as i32;
                let ky_max = ((bounds.bottom().as_f32() - world_zero_y) / step).ceil() as i32;

                let half = DOT_SIZE * 0.5;
                for ky in ky_min..=ky_max {
                    let y = world_zero_y + ky as f32 * step;
                    for kx in kx_min..=kx_max {
                        let x = world_zero_x + kx as f32 * step;
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(x - half), px(y - half)),
                                size(px(DOT_SIZE), px(DOT_SIZE)),
                            ),
                            dot_color,
                        ));
                    }
                }
            },
        )
        .absolute()
        .size_full()
    }

    fn render_edges_canvas(
        &self,
        visible_world: (f32, f32, f32, f32),
        p: &Palette,
    ) -> impl IntoElement {
        let z = self.zoom;
        let view_origin = self.view_origin;
        let edge_base = composite(p.muted, 0.78, p.bg);
        let normal_stroke = rgb(edge_base);
        let dimmed_stroke = with_alpha(edge_base, DIM_OPACITY);
        let active_stroke = rgb(p.accent);
        let circle_bg = rgb(p.bg);
        let has_selection = self.selected.is_some();
        let selected_clone = self.selected.clone();
        let routed_edges = Arc::clone(&self.routed_edges);
        let content_origin = self.content_origin.clone();
        let draw_circles = z >= LOD_COMPACT_ZOOM;

        canvas(
            move |bounds, _, _| {
                content_origin.set((bounds.origin.x.as_f32(), bounds.origin.y.as_f32()));
            },
            move |bounds, (), window, _| {
                let o = bounds.origin;
                let to_screen = |pt: Pt| {
                    point(
                        o.x + px((pt.x - view_origin.0) * z),
                        o.y + px((pt.y - view_origin.1) * z),
                    )
                };
                let is_highlighted = |edge: &RoutedEdge| match &selected_clone {
                    Some(ErSelection::Table(tid)) => {
                        edge.child_table == *tid || edge.parent_table == *tid
                    }
                    Some(ErSelection::Relation(rid)) => edge.relation_id == *rid,
                    None => false,
                };

                let base_stroke_w = (1.5 * z).max(0.9);
                let base_stroke_color = if has_selection {
                    dimmed_stroke
                } else {
                    normal_stroke
                };
                let hi_stroke_w = (1.8 * z).max(1.2);

                let mut base_pb = PathBuilder::stroke(px(base_stroke_w));
                let mut base_has_segs = false;
                let mut hi_pb = PathBuilder::stroke(px(hi_stroke_w));
                let mut hi_has_segs = false;
                let mut base_circles = Vec::new();
                let mut hi_circles = Vec::new();

                for edge in routed_edges.iter() {
                    if !bounds_intersect(edge.bounds, visible_world) {
                        continue;
                    }
                    let hi = is_highlighted(edge);
                    let (pb, has_segs, circles_out) = if hi {
                        (&mut hi_pb, &mut hi_has_segs, &mut hi_circles)
                    } else {
                        (&mut base_pb, &mut base_has_segs, &mut base_circles)
                    };

                    for seg in &edge.segments {
                        match *seg {
                            PathSegment::Line(a, b) => {
                                pb.move_to(to_screen(a));
                                pb.line_to(to_screen(b));
                                *has_segs = true;
                            }
                            PathSegment::Cubic(p0, c1, c2, p3) => {
                                pb.move_to(to_screen(p0));
                                pb.cubic_bezier_to(
                                    to_screen(p3),
                                    to_screen(c1),
                                    to_screen(c2),
                                );
                                *has_segs = true;
                            }
                        }
                    }

                    if draw_circles {
                        for circle in &edge.circles {
                            let r = circle.radius.abs();
                            let cbox = (
                                circle.center.x - r,
                                circle.center.y - r,
                                circle.center.x + r,
                                circle.center.y + r,
                            );
                            if bounds_intersect(cbox, visible_world) {
                                circles_out.push(*circle);
                            }
                        }
                    }
                }

                if base_has_segs && let Ok(path) = base_pb.build() {
                    window.paint_path(path, base_stroke_color);
                }
                for circle in base_circles {
                    let c = to_screen(circle.center);
                    let r = (circle.radius * z).max(1.5);
                    let outer = r + base_stroke_w * 0.5;
                    window.paint_quad(quad(
                        Bounds::new(
                            point(c.x - px(outer), c.y - px(outer)),
                            size(px(outer * 2.0), px(outer * 2.0)),
                        ),
                        Corners::all(px(outer)),
                        circle_bg,
                        Edges::all(px(base_stroke_w)),
                        base_stroke_color,
                        BorderStyle::Solid,
                    ));
                }

                if hi_has_segs && let Ok(path) = hi_pb.build() {
                    window.paint_path(path, active_stroke);
                }
                for circle in hi_circles {
                    let c = to_screen(circle.center);
                    let r = (circle.radius * z).max(1.5);
                    let outer = r + hi_stroke_w * 0.5;
                    window.paint_quad(quad(
                        Bounds::new(
                            point(c.x - px(outer), c.y - px(outer)),
                            size(px(outer * 2.0), px(outer * 2.0)),
                        ),
                        Corners::all(px(outer)),
                        circle_bg,
                        Edges::all(px(hi_stroke_w)),
                        active_stroke,
                        BorderStyle::Solid,
                    ));
                }
            },
        )
        .absolute()
        .size_full()
    }

    fn render_empty_canvas(
        &self,
        p: &Palette,
        message: &'static str,
        action: MantaButton,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(rgb(p.bg))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                Icon::new(IconName::Network)
                    .size(px(28.))
                    .text_color(rgb(p.muted)),
            )
            .child(
                div()
                    .type_role(TypeRole::Body)
                    .text_color(rgb(p.muted))
                    .child(message),
            )
            .child(action)
            .children(self.render_toast(cx))
            .into_any_element()
    }

    fn render_canvas(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);

        if self.graph.tables.is_empty() {
            let btn = ghost_button("er-empty-refresh", tr("Refresh"), Some(IconName::RefreshCw))
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(ErDiagramEvent::RefreshRequested);
                }));
            return self.render_empty_canvas(&p, tr("No tables in this schema"), btn, cx);
        }

        if self.layout.cards.is_empty() {
            let btn = ghost_button("er-show-isolated", tr("Show Isolated Tables"), None)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_isolated(cx)));
            return self.render_empty_canvas(
                &p,
                tr("All tables in this schema are isolated (no foreign keys)"),
                btn,
                cx,
            );
        }

        let z = self.zoom;
        let (content_w, content_h) = self.content_bounds();
        let scroll_off = self.scroll.offset();
        let scroll_xy = (scroll_off.x.as_f32(), scroll_off.y.as_f32());
        self.last_cull_scroll.set(scroll_xy);
        let visible_world = visible_world_rect(
            self.viewport.get(),
            scroll_xy,
            self.view_origin,
            z,
            CULL_MARGIN_PX,
        );
        let dragging_table_id = match &self.drag_mode {
            Some(DragMode::MoveCard { table_id, .. }) => Some(table_id.as_str()),
            _ => None,
        };
        let active_set = self.active_highlight_tables();
        let search_set: HashSet<&str> = self.search_matches.iter().map(String::as_str).collect();
        let current_search_id = self
            .search_matches
            .get(self.search_cursor)
            .map(String::as_str);

        let cards: Vec<_> = self
            .layout
            .ordered_cards()
            .into_iter()
            .enumerate()
            .filter_map(|(idx, card)| {
                if dragging_table_id != Some(card.table_id.as_str())
                    && !is_card_in_viewport(card, visible_world)
                {
                    return None;
                }
                let table = self.graph.table(&card.table_id)?;
                let dimmed = active_set
                    .as_ref()
                    .is_some_and(|set| !set.contains(table.id.as_str()));
                let is_search_match = search_set.contains(table.id.as_str());
                let is_current_match = current_search_id == Some(table.id.as_str());
                Some(self.render_table_card(
                    idx,
                    card,
                    table,
                    dimmed,
                    is_search_match,
                    is_current_match,
                    &p,
                    cx,
                ))
            })
            .collect();

        let is_dragging = matches!(
            self.drag_mode,
            Some(DragMode::Pan { .. }) | Some(DragMode::MoveCard { moved: true, .. })
        );

        let content = div()
            .id("er-canvas-content")
            .relative()
            .min_w_full()
            .min_h_full()
            .w(px(content_w * z))
            .h(px(content_h * z))
            .cursor(if is_dragging {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.take_focus(window, cx);
                    this.drag_mode = Some(DragMode::Pan {
                        start_mouse: event.position,
                        start_offset: this.scroll.offset(),
                    });
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                let m = &event.modifiers;
                let zoom_key = if cfg!(target_os = "macos") {
                    m.platform
                } else {
                    m.control
                };
                if !zoom_key {
                    if !this.scroll_cull_pending {
                        this.scroll_cull_pending = true;
                        cx.on_next_frame(window, |this, _, cx| {
                            this.scroll_cull_pending = false;
                            let cur = this.scroll.offset();
                            let last = this.last_cull_scroll.get();
                            if (cur.x.as_f32() - last.0).abs() > CULL_REBUILD_THRESHOLD_PX
                                || (cur.y.as_f32() - last.1).abs() > CULL_REBUILD_THRESHOLD_PX
                            {
                                cx.notify();
                            }
                        });
                    }
                    return;
                }
                let delta = match event.delta {
                    ScrollDelta::Lines(lines) => WheelDelta::Lines(lines.y),
                    ScrollDelta::Pixels(pixels) => WheelDelta::Pixels(pixels.y.as_f32()),
                };
                let (steps, carry) = wheel_zoom_steps(this.wheel_carry, delta);
                this.wheel_carry = carry;
                if steps != 0 {
                    let target = step_er_zoom(this.zoom, steps as f32 * ZOOM_STEP);
                    this.zoom_around_screen(target, Some(event.position));
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .child(self.render_edges_canvas(visible_world, &p))
            .children(cards);

        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(self.render_dot_canvas(&p))
            .child(
                div()
                    .id("er-diagram-scroll")
                    .size_full()
                    .overflow_scroll()
                    .track_scroll(&self.scroll)
                    .child(content),
            )
            .child(self.render_zoom_pill(cx))
            .children(self.render_toast(cx))
            .into_any_element()
    }

    fn active_highlight_tables(&self) -> Option<HashSet<&str>> {
        match &self.selected {
            Some(ErSelection::Table(tid)) => {
                let mut set = HashSet::new();
                if let Some(t) = self.graph.table(tid) {
                    set.insert(t.id.as_str());
                }
                for rel in &self.graph.relations {
                    if rel.child_table == *tid {
                        set.insert(rel.parent_table.as_str());
                    } else if rel.parent_table == *tid {
                        set.insert(rel.child_table.as_str());
                    }
                }
                Some(set)
            }
            Some(ErSelection::Relation(rid)) => {
                let rel = self.graph.relation(rid)?;
                let mut set = HashSet::new();
                set.insert(rel.child_table.as_str());
                set.insert(rel.parent_table.as_str());
                Some(set)
            }
            None => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_table_card(
        &self,
        idx: usize,
        card: &CardRect,
        table: &ErTable,
        dimmed: bool,
        is_search_match: bool,
        is_current_match: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let z = self.zoom;
        let mono = mono_font(cx);
        let (ox, oy) = self.view_origin;
        let radius = px((6.0 * z).max(3.0));
        let is_selected = matches!(&self.selected, Some(ErSelection::Table(id)) if id == &table.id);
        let is_focus_anchor = self.focus_anchor.as_deref() == Some(table.id.as_str());

        let swatch = if self.cluster_colors {
            table
                .cluster_color_index
                .map(|c| highlight_swatch_rgb(ER_CLUSTER_SWATCHES[c % ER_CLUSTER_SWATCHES.len()]))
        } else {
            None
        };
        let header_bg = match swatch {
            Some(s) => composite(s, 0.14, p.thead),
            None => p.thead,
        };
        let base_border = match swatch {
            Some(s) => composite(s, 0.45, p.border),
            None => p.border,
        };

        let (pk_fg_u32, pk_bg_u32) = pk_badge_colors(p);
        let (fk_fg_u32, fk_bg_u32) = fk_badge_colors(p);
        let pk_bg = rgb(pk_bg_u32);
        let pk_fg = rgb(pk_fg_u32);
        let fk_bg = rgb(fk_bg_u32);
        let fk_fg = rgb(fk_fg_u32);

        let selected_rel = match &self.selected {
            Some(ErSelection::Relation(rid)) => self.graph.relation(rid),
            _ => None,
        };

        let table_id = table.id.clone();
        let orig_x = card.x;
        let orig_y = card.y;
        let compact_lod = is_compact_lod(z);

        let header = div()
            .relative()
            .w_full()
            .h(px(HEADER_H * z))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.0 * z))
            .px(px((10.0 * z).max(4.0)))
            .bg(rgb(header_bg))
            .border_b_1()
            .border_color(rgb(p.border))
            .when_some(swatch, |d, s| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px((3.0 * z).max(1.5)))
                        .bg(rgb(s)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px((12.0 * z).max(8.5)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.text))
                    .child(table.name.clone()),
            )
            .when(is_focus_anchor, |d| {
                d.child(
                    Icon::new(IconName::Focus)
                        .size(px((11.0 * z).max(8.0)))
                        .text_color(rgb(p.accent)),
                )
            });

        let border_overlay = div()
            .absolute()
            .inset_0()
            .rounded(radius)
            .when(is_selected, |d| d.border_2().border_color(rgb(p.accent)))
            .when(!is_selected && is_current_match, |d| {
                d.border_2().border_color(rgb(p.warning))
            })
            .when(!is_selected && !is_current_match && is_search_match, |d| {
                d.border_2()
                    .border_color(rgb(composite(p.warning, 0.70, p.border)))
            })
            .when(!is_selected && !is_search_match, |d| {
                d.border_1().border_color(rgb(base_border))
            });

        let base_card = div()
            .id(("er-table-card", idx))
            .absolute()
            .left(px((card.x - ox) * z))
            .top(px((card.y - oy) * z))
            .w(px(card.w * z))
            .h(px(card.h * z))
            .flex()
            .flex_col()
            .rounded(radius)
            .bg(rgb(p.panel))
            .overflow_hidden()
            .cursor_pointer()
            .when(dimmed && !is_search_match, |d| d.opacity(DIM_OPACITY))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.take_focus(window, cx);
                    if event.click_count >= 2 {
                        this.drag_mode = None;
                        cx.emit(ErDiagramEvent::OpenTable(table_id.clone()));
                        return;
                    }
                    this.drag_mode = Some(DragMode::MoveCard {
                        table_id: table_id.clone(),
                        start_mouse: event.position,
                        orig_pos: (orig_x, orig_y),
                        moved: false,
                    });
                }),
            )
            .child(header);

        if compact_lod {
            let col_count = table.columns.len();
            let fk_count = table.columns.iter().filter(|c| c.is_fk).count();
            let summary = if fk_count > 0 {
                trf!("{columns} cols · {foreign_keys} FK", columns = col_count, foreign_keys = fk_count)
            } else {
                trf!("{count} cols", count = col_count)
            };
            return base_card
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .px(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(9.0))
                        .text_color(rgb(p.muted))
                        .truncate()
                        .child(summary),
                )
                .child(border_overlay);
        }

        let visible = table.visible_columns(self.detail_level);
        let hidden_count = table.columns.len().saturating_sub(visible.len());

        let rows = visible.into_iter().enumerate().map(|(row_idx, (_, col))| {
            let is_rel_col = selected_rel.is_some_and(|rel| {
                (rel.child_table == table.id && rel.child_columns.iter().any(|c| c == &col.name))
                    || (rel.parent_table == table.id
                        && rel.parent_columns.iter().any(|c| c == &col.name))
            });
            let row_bg = if is_rel_col {
                Some(rgb(selected_rel_row_bg(p)))
            } else if row_idx % 2 == 1 {
                Some(rgb(p.zebra))
            } else {
                None
            };
            let badge = |text: &'static str, bg: Rgba, fg: Rgba| {
                div()
                    .flex_none()
                    .w(px(20.0 * z))
                    .h(px(13.0 * z))
                    .rounded(px(3.0 * z))
                    .bg(bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(mono.clone())
                    .text_size(px(8.5 * z))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(fg)
                    .child(text)
            };

            div()
                .w_full()
                .h(px(ROW_H * z))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.0 * z))
                .px(px(8.0 * z))
                .when_some(row_bg, |d, bg| d.bg(bg))
                .when(col.is_pk, |d| d.child(badge("PK", pk_bg, pk_fg)))
                .when(col.is_fk, |d| d.child(badge("FK", fk_bg, fk_fg)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5 * z))
                        .text_color(rgb(p.text))
                        .child(col.name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .min_w_0()
                        .max_w(px(card.w * 0.42 * z))
                        .truncate()
                        .font_family(mono.clone())
                        .text_size(px(10.5 * z))
                        .text_color(rgb(p.muted))
                        .child(col.data_type.clone()),
                )
        });

        base_card
            .children(rows)
            .when(
                self.detail_level == DetailLevel::KeysOnly && hidden_count > 0,
                |d| {
                    d.child(
                        div()
                            .w_full()
                            .h(px(FOOTER_H * z))
                            .flex()
                            .flex_none()
                            .items_center()
                            .px(px(10.0 * z))
                            .border_t_1()
                            .border_color(rgb(p.border))
                            .text_size(px(10.0 * z))
                            .text_color(rgb(p.muted))
                            .child(trf!("+{count} more columns", count = hidden_count)),
                    )
                },
            )
            .child(border_overlay)
    }

    fn render_zoom_pill(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = palette(cx);
        div()
            .id("er-zoom-pill")
            .absolute()
            .right_3()
            .bottom_3()
            .occlude()
            .flex()
            .items_center()
            .gap_0p5()
            .px_1()
            .py_0p5()
            .corner_md()
            .bg(rgb(p.tabbar))
            .border_1()
            .border_color(rgb(p.border))
            .shadow_md()
            .type_role(TypeRole::Secondary)
            .child(
                icon_button("er-zoom-out", IconName::ZoomOut, tr("Zoom out"))
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.zoom_by(-ZOOM_STEP, None, cx);
                    })),
            )
            .child(
                MantaButton::new("er-zoom-reset")
                    .label(format!("{:.0}%", self.zoom * 100.0))
                    .ghost()
                    .size(ButtonSize::Compact)
                    .tooltip(tr("Reset to 100%"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.zoom_by(0.0, None, cx);
                    })),
            )
            .child(
                icon_button("er-zoom-in", IconName::ZoomIn, tr("Zoom in"))
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.zoom_by(ZOOM_STEP, None, cx);
                    })),
            )
            .child(div().w(px(1.)).h(px(14.)).mx_0p5().bg(rgb(p.border)))
            .child(
                MantaButton::new("er-zoom-fit")
                    .icon(Icon::new(IconName::Maximize2))
                    .label(tr("Fit"))
                    .ghost()
                    .size(ButtonSize::Compact)
                    .tooltip(tr("Fit diagram to view"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.fit(cx))),
            )
    }

    fn render_toast(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let toast = self.toast.as_ref()?;
        let p = palette(cx);
        let mono = mono_font(cx);

        let (icon, color, title, detail, reveal_path, sticky) = match toast {
            ErToast::Exported { path, label } => {
                let display = tilde_path(path);
                let tip = display.clone();
                let detail = div()
                    .id("er-toast-path")
                    .font_family(mono)
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .child(display)
                    .tooltip(move |window, cx| {
                        tooltip_sized(Tooltip::new(tip.clone())).build(window, cx)
                    })
                    .into_any_element();
                (
                    IconName::CircleCheck,
                    p.success,
                    label.clone(),
                    Some(detail),
                    Some(path.clone()),
                    false,
                )
            }
            ErToast::Copied(msg) => (
                IconName::CircleCheck,
                p.success,
                msg.clone(),
                None,
                None,
                false,
            ),
            ErToast::Error(err) => (
                IconName::CircleAlert,
                p.danger,
                tr("Export failed").to_string(),
                Some(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(err.clone())
                        .into_any_element(),
                ),
                None,
                true,
            ),
        };

        Some(
            div()
                .id("er-toast")
                .occlude()
                .absolute()
                .left(px(12.))
                .bottom(px(12.))
                .w(px(320.))
                .max_w(relative(0.85))
                .flex()
                .items_start()
                .gap_2p5()
                .px_3()
                .py_2()
                .corner_md()
                .border_1()
                .border_color(rgb(p.popover_border))
                .bg(rgb(p.popover))
                .shadow_lg()
                .type_role(TypeRole::Body)
                .text_color(rgb(p.text))
                .child(
                    Icon::new(icon)
                        .flex_none()
                        .size_4()
                        .mt_0p5()
                        .text_color(rgb(color)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(div().truncate().child(title))
                        .children(detail),
                )
                .when_some(reveal_path, |d, path| {
                    d.child(
                        ghost_button("er-toast-reveal", tr("Show in folder"), None)
                            .flex_none()
                            .on_click(move |_, _, cx| cx.reveal_path(&path)),
                    )
                })
                .when(sticky, |d| {
                    d.child(
                        icon_button("er-toast-close", IconName::Close, tr("Dismiss"))
                            .size(ButtonSize::IconSm)
                            .flex_none()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.dismiss_toast(cx);
                            })),
                    )
                }),
        )
    }

    fn render_inspector(&self, weak: &WeakEntity<Self>, cx: &App) -> Option<Stateful<Div>> {
        let sel = self.selected.as_ref()?;
        match sel {
            ErSelection::Table(table_id) => {
                let table = self.graph.table(table_id)?;
                Some(self.render_table_inspector(table, weak, cx))
            }
            ErSelection::Relation(rel_id) => {
                let rel = self.graph.relation(rel_id)?;
                Some(self.render_relation_inspector(rel, weak, cx))
            }
        }
    }

    fn inspector_shell(
        dot_color: u32,
        title: String,
        subtitle: Option<Div>,
        body: Stateful<Div>,
        footer: Option<Div>,
        p: &Palette,
        weak: &WeakEntity<Self>,
    ) -> Stateful<Div> {
        let w_close = weak.clone();
        let w_focus = weak.clone();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_2p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex_none()
                    .size(px(8.))
                    .rounded_full()
                    .bg(rgb(dot_color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .truncate()
                            .type_role(TypeRole::SectionTitle)
                            .text_color(rgb(p.text))
                            .child(title),
                    )
                    .children(subtitle),
            )
            .child(
                icon_button("er-inspector-close", IconName::Close, tr("Clear selection (Esc)"))
                    .size(ButtonSize::IconSm)
                    .flex_none()
                    .on_click(move |_, window, cx| {
                        w_close
                            .update(cx, |this, cx| this.select(None, window, cx))
                            .ok();
                    }),
            );

        div()
            .id("er-inspector")
            .size_full()
            .flex()
            .flex_col()
            .type_role(TypeRole::Secondary)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if !window.default_prevented() {
                    w_focus
                        .update(cx, |this, cx| this.take_focus(window, cx))
                        .ok();
                }
            })
            .child(header)
            .child(body)
            .children(footer)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_fk_relation_card(
        &self,
        id_prefix: &'static str,
        idx: usize,
        expr: String,
        badge_or_sublabel: Result<(&'static str, String), String>,
        rel: &ErRelation,
        target_id: String,
        p: &Palette,
        mono: SharedString,
        weak: &WeakEntity<Self>,
    ) -> Stateful<Div> {
        let in_view = self.layout.card(&target_id).is_some();
        let top = match badge_or_sublabel {
            Ok((_, chip)) => {
                let (chip_fg, chip_bg) = fk_badge_colors(p);
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono)
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.text))
                            .child(expr),
                    )
                    .child(inspector_chip(chip, chip_fg, chip_bg))
            }
            Err(sub) => div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .truncate()
                        .font_family(mono)
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(expr),
                )
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(sub),
                ),
        };

        div()
            .id((id_prefix, idx))
            .p_2()
            .corner_md()
            .bg(rgb(p.panel))
            .border_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_col()
            .gap_1()
            .when(in_view, |d| {
                let w = weak.clone();
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(move |_, window, cx| {
                        let target = target_id.clone();
                        w.update(cx, |this, cx| {
                            this.navigate_to_table(target, window, cx);
                        })
                        .ok();
                    })
            })
            .child(top)
            .children(render_fk_rule_badges(
                rel.on_delete.as_deref(),
                rel.on_update.as_deref(),
                p,
            ))
            .when(!in_view, |d| {
                d.child(
                    div()
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child(tr("outside focus")),
                )
            })
    }

    fn render_table_inspector(
        &self,
        table: &ErTable,
        weak: &WeakEntity<Self>,
        cx: &App,
    ) -> Stateful<Div> {
        let p = palette(cx);
        let mono = mono_font(cx);

        let dot_color = if self.cluster_colors
            && let Some(idx) = table.cluster_color_index
        {
            highlight_swatch_rgb(ER_CLUSTER_SWATCHES[idx % ER_CLUSTER_SWATCHES.len()])
        } else {
            p.accent
        };

        let outgoing: Vec<&ErRelation> = self
            .graph
            .relations
            .iter()
            .filter(|r| r.child_table == table.id)
            .collect();
        let incoming: Vec<&ErRelation> = self
            .graph
            .relations
            .iter()
            .filter(|r| r.parent_table == table.id)
            .collect();
        let indexes = self.table_indexes(&table.id);
        let is_focus_anchor = self.focus_anchor.as_deref() == Some(table.id.as_str());

        let subtitle = div()
            .flex()
            .items_center()
            .gap_1p5()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .when_some(table.schema.clone(), |d, schema| {
                d.child(
                    div()
                        .px_1()
                        .corner_sm()
                        .bg(rgb(p.panel))
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(schema),
                )
            })
            .child(trf!("{count} cols", count = table.columns.len()));

        let outgoing_cards: Vec<_> = outgoing
            .iter()
            .enumerate()
            .map(|(i, rel)| {
                let parent_name = self.table_display_name(&rel.parent_table);
                let expr = format!(
                    "{} → {}.{}",
                    rel.child_columns.join(", "),
                    parent_name,
                    rel.parent_columns.join(", ")
                );
                let chip = format!(
                    "{} : {}",
                    cardinality_short(rel.child_cardinality),
                    cardinality_short(rel.parent_cardinality)
                );
                self.render_fk_relation_card(
                    "er-ins-out",
                    i,
                    expr,
                    Ok(("", chip)),
                    rel,
                    rel.parent_table.clone(),
                    &p,
                    mono.clone(),
                    weak,
                )
            })
            .collect();

        let external_cards: Vec<_> = table
            .external_fks
            .iter()
            .enumerate()
            .map(|(i, ext)| render_external_fk_card(i, ext, &p, mono.clone()))
            .collect();

        let incoming_cards: Vec<_> = incoming
            .iter()
            .enumerate()
            .map(|(i, rel)| {
                let child_name = self.table_display_name(&rel.child_table);
                let expr = format!(
                    "{child_name}.{} → {}",
                    rel.child_columns.join(", "),
                    rel.parent_columns.join(", ")
                );
                let kind = if matches!(
                    rel.child_cardinality,
                    Cardinality::One | Cardinality::ZeroOrOne
                ) {
                    "one-to-one"
                } else {
                    "many-to-one"
                };
                let sub = format!(
                    "{kind} ({} : {})",
                    cardinality_short(rel.child_cardinality),
                    cardinality_short(rel.parent_cardinality)
                );
                self.render_fk_relation_card(
                    "er-ins-in",
                    i,
                    expr,
                    Err(sub),
                    rel,
                    rel.child_table.clone(),
                    &p,
                    mono.clone(),
                    weak,
                )
            })
            .collect();

        let index_rows = indexes
            .iter()
            .map(|idx| render_index_card(idx, &p, mono.clone()));

        let table_id_data = table.id.clone();
        let table_id_struct = table.id.clone();
        let table_id_focus = table.id.clone();

        let body = div()
            .id("er-inspector-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_3()
            .when(!outgoing.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(inspector_heading(tr("OUTGOING FKS"), Some(outgoing.len()), &p))
                        .children(outgoing_cards),
                )
            })
            .when(!table.external_fks.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(inspector_heading(
                            tr("EXTERNAL FKS"),
                            Some(table.external_fks.len()),
                            &p,
                        ))
                        .children(external_cards),
                )
            })
            .when(!incoming.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(inspector_heading(tr("REFERENCED BY"), Some(incoming.len()), &p))
                        .children(incoming_cards),
                )
            })
            .when(!indexes.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(inspector_heading(tr("INDEXES"), Some(indexes.len()), &p))
                        .children(index_rows),
                )
            })
            .when(
                outgoing.is_empty()
                    && table.external_fks.is_empty()
                    && incoming.is_empty()
                    && indexes.is_empty(),
                |d| {
                    d.child(
                        div()
                            .py_3()
                            .text_color(rgb(p.muted))
                            .child(tr("No foreign keys or indexes declared.")),
                    )
                },
            );

        let w_data = weak.clone();
        let w_struct = weak.clone();
        let w_focus = weak.clone();
        let footer = div()
            .flex_none()
            .px_3()
            .py_2p5()
            .border_t_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        primary_button("er-ins-open-data", tr("Open Data"), Some(IconName::Table))
                            .flex_1()
                            .on_click(move |_, _, cx| {
                                let id = table_id_data.clone();
                                w_data
                                    .update(cx, |_, cx| {
                                        cx.emit(ErDiagramEvent::OpenTable(id));
                                    })
                                    .ok();
                            }),
                    )
                    .child(
                        ghost_button(
                            "er-ins-open-struct",
                            tr("Open Structure"),
                            Some(IconName::TableProperties),
                        )
                        .outline()
                        .flex_1()
                        .on_click(move |_, _, cx| {
                            let id = table_id_struct.clone();
                            w_struct
                                .update(cx, |_, cx| {
                                    cx.emit(ErDiagramEvent::OpenStructure(id));
                                })
                                .ok();
                        }),
                    ),
            )
            .child(
                ghost_button(
                    "er-ins-focus-table",
                    if is_focus_anchor {
                        tr("Exit Focus")
                    } else {
                        tr("Focus this table")
                    },
                    Some(IconName::Focus),
                )
                .outline()
                .w_full()
                .selected(is_focus_anchor)
                .on_click(move |_, _, cx| {
                    let id = table_id_focus.clone();
                    w_focus
                        .update(cx, |this, cx| {
                            if is_focus_anchor {
                                this.set_focus_anchor(None, cx);
                            } else {
                                this.set_focus_anchor(Some(id), cx);
                            }
                        })
                        .ok();
                }),
            );

        Self::inspector_shell(
            dot_color,
            table.name.clone(),
            Some(subtitle),
            body,
            Some(footer),
            &p,
            weak,
        )
    }

    fn render_relation_inspector(
        &self,
        rel: &ErRelation,
        weak: &WeakEntity<Self>,
        cx: &App,
    ) -> Stateful<Div> {
        let p = palette(cx);
        let mono = mono_font(cx);

        let child_name = self.table_display_name(&rel.child_table);
        let parent_name = self.table_display_name(&rel.parent_table);
        let title = rel
            .name
            .clone()
            .unwrap_or_else(|| tr("Foreign Key").to_string());
        let summary_expr = format!(
            "{child_name}({}) → {parent_name}({})",
            rel.child_columns.join(", "),
            rel.parent_columns.join(", ")
        );
        let plain_english = relation_summary_phrase(
            &child_name,
            rel.child_cardinality,
            &parent_name,
            rel.parent_cardinality,
        );
        let card_ratio = format!(
            "{} : {}",
            cardinality_short(rel.child_cardinality),
            cardinality_short(rel.parent_cardinality)
        );

        let child_id = rel.child_table.clone();
        let parent_id = rel.parent_table.clone();
        let child_in_view = self.layout.card(&child_id).is_some();
        let parent_in_view = self.layout.card(&parent_id).is_some();

        let w_child = weak.clone();
        let w_parent = weak.clone();
        let body = div()
            .id("er-inspector-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .py_2p5()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(inspector_heading(tr("RELATIONSHIP"), None, &p))
                    .child(
                        div()
                            .p_2()
                            .corner_md()
                            .bg(rgb(p.panel))
                            .border_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .font_family(mono)
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.text))
                                    .child(summary_expr),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child({
                                        let (fg, bg) = pk_badge_colors(&p);
                                        inspector_chip(card_ratio, fg, bg)
                                    })
                                    .when(rel.is_self_ref, |d| {
                                        let (fg, bg) = fk_badge_colors(&p);
                                        d.child(inspector_chip(tr("self-ref"), fg, bg))
                                    }),
                            )
                            .child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(plain_english),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(inspector_heading(tr("REFERENTIAL ACTIONS"), None, &p))
                    .child(
                        match render_fk_rule_badges(
                            rel.on_delete.as_deref(),
                            rel.on_update.as_deref(),
                            &p,
                        ) {
                            Some(badges) => badges,
                            None => div().text_color(rgb(p.muted)).child(tr("Default (NO ACTION)")),
                        },
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(inspector_heading(tr("JUMP TO TABLE"), None, &p))
                    .child(
                        ghost_button(
                            "er-rel-jump-child",
                            trf!("Child: {table}", table = child_name),
                            Some(IconName::ArrowRight),
                        )
                        .outline()
                        .w_full()
                        .disabled(!child_in_view)
                        .on_click(move |_, window, cx| {
                            let id = child_id.clone();
                            w_child
                                .update(cx, |this, cx| {
                                    this.navigate_to_table(id, window, cx);
                                })
                                .ok();
                        }),
                    )
                    .child(
                        ghost_button(
                            "er-rel-jump-parent",
                            trf!("Parent: {table}", table = parent_name),
                            Some(IconName::ArrowRight),
                        )
                        .outline()
                        .w_full()
                        .disabled(!parent_in_view)
                        .on_click(move |_, window, cx| {
                            let id = parent_id.clone();
                            w_parent
                                .update(cx, |this, cx| {
                                    this.navigate_to_table(id, window, cx);
                                })
                                .ok();
                        }),
                    ),
            );

        Self::inspector_shell(p.accent, title, None, body, None, &p, weak)
    }

    fn table_display_name(&self, table_id: &str) -> String {
        self.graph
            .table(table_id)
            .map_or(table_id, |t| t.name.as_str())
            .to_string()
    }

    fn table_indexes(&self, table_id: &str) -> Vec<&IndexInfo> {
        self.objects
            .iter()
            .find(|obj| {
                obj.kind == "table"
                    && object_ref(self.engine, obj.schema.as_deref(), &obj.name) == table_id
            })
            .map(|obj| obj.indexes.iter().collect())
            .unwrap_or_default()
    }
}

/// A control in the ER pane header, in fold-last-first order (the schema picker folds first).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ErHeaderControl {
    DetailLevel,
    Inspector,
    Refresh,
    Focus,
    Isolated,
    ClusterColors,
    AutoLayout,
    Export,
    Schema,
    More,
}

/// Splits the header's controls into inline and folded ones for a pane `pane_px` wide; `⋯` is
/// always inline. The header keeps ~220px for its icon, title and close button.
fn er_header_partition(
    pane_px: f32,
    has_isolated: bool,
) -> (Vec<ErHeaderControl>, Vec<ErHeaderControl>) {
    use ErHeaderControl::*;
    let mut controls = vec![
        (DetailLevel, (120.0, false)),
        (Inspector, (28.0, false)),
        (Refresh, (28.0, false)),
        (Focus, (66.0, false)),
    ];
    if has_isolated {
        controls.push((Isolated, (96.0, false)));
    }
    controls.extend([
        (ClusterColors, (28.0, false)),
        (AutoLayout, (116.0, false)),
        (Export, (96.0, false)),
        (Schema, (110.0, false)),
        (More, (28.0, true)),
    ]);
    let spec: Vec<(f32, bool)> = controls.iter().map(|(_, s)| *s).collect();
    let (inline, overflow) =
        partition_toolbar_actions((pane_px - 220.0).max(0.0), &spec, 4.0, 0.0);
    let pick = |idx: Vec<usize>| idx.into_iter().map(|i| controls[i].0).collect();
    (pick(inline), pick(overflow))
}

impl Render for ErDiagramView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_auto_fit(window, cx);

        div()
            .key_context(ER_DIAGRAM)
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(palette(cx).bg))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.handle_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    this.handle_mouse_up(event, window, cx);
                }),
            )
            .on_action(cx.listener(|_, _: &RefreshErDiagram, _, cx| {
                cx.emit(ErDiagramEvent::RefreshRequested);
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.handle_escape(window, cx);
            }))
            .child(width_probe(self.toolbar_width.clone(), cx.entity().downgrade()))
            .children(self.render_search_strip(&palette(cx), cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.render_canvas(cx)),
            )
    }
}

fn build_er_export_menu(menu: Menu, weak: &WeakEntity<ErDiagramView>) -> Menu {
    let w_png = weak.clone();
    let w_svg = weak.clone();
    let w_mmd = weak.clone();
    menu.item(
        MenuItem::new(tr("Export PNG (2×)…")).on_click(move |_, window, cx| {
            w_png
                .update(cx, |this, cx| {
                    this.start_export(ExportFormatKind::Png, window, cx)
                })
                .ok();
        }),
    )
    .item(
        MenuItem::new(tr("Export SVG…")).on_click(move |_, window, cx| {
            w_svg
                .update(cx, |this, cx| {
                    this.start_export(ExportFormatKind::Svg, window, cx)
                })
                .ok();
        }),
    )
    .separator()
    .item(MenuItem::new(tr("Copy Mermaid")).on_click(move |_, _, cx| {
        w_mmd.update(cx, |this, cx| this.copy_mermaid(cx)).ok();
    }))
}

fn text_width(ts: &TextSystem, font: &Font, size: f32, text: &str) -> f32 {
    let id = ts.resolve_font(font);
    text.chars()
        .map(|c| {
            ts.advance(id, px(size), c)
                .map_or(size * 0.6, |a| a.width.as_f32())
        })
        .sum()
}

fn load_initial_prefs(
    layouts: &ErLayoutHandle,
    key: &str,
    graph: &ErGraph,
) -> (ErLayoutPrefs, bool) {
    let has_stored = layouts.store().layouts.contains_key(key);
    let mut prefs = layouts.get(key);
    if !has_stored {
        prefs.detail_level = default_detail_level_for(graph);
    }
    let show_isolated = if has_stored {
        prefs.show_isolated
    } else {
        default_show_isolated_for(graph)
    };
    (prefs, show_isolated)
}

fn default_show_isolated_for(graph: &ErGraph) -> bool {
    let connected = graph.tables.iter().filter(|t| !t.isolated).count();
    connected == 0 || graph.tables.len() <= SMALL_SCHEMA_ISOLATED_THRESHOLD
}

fn compute_view_origin(layout: &ErLayout, focus_active: bool) -> (f32, f32) {
    if layout.cards.is_empty() {
        return (0.0, 0.0);
    }
    let min_x = layout
        .cards
        .values()
        .map(|c| c.x)
        .fold(f32::INFINITY, f32::min);
    let min_y = layout
        .cards
        .values()
        .map(|c| c.y)
        .fold(f32::INFINITY, f32::min);
    if focus_active {
        (min_x - CANVAS_PAD, min_y - CANVAS_PAD)
    } else {
        ((min_x - CANVAS_PAD).min(0.0), (min_y - CANVAS_PAD).min(0.0))
    }
}

fn inspector_heading(title: &'static str, count: Option<usize>, p: &Palette) -> Div {
    let d = div()
        .flex()
        .items_center()
        .gap_1p5()
        .type_role(TypeRole::GroupLabel)
        .text_color(rgb(p.muted))
        .child(title);
    match count {
        Some(n) => d.child(
            div()
                .px_1()
                .corner_md()
                .bg(rgb(composite(p.muted, 0.15, p.sidebar2)))
                .type_role(TypeRole::Micro)
                .text_color(rgb(p.text))
                .child(n.to_string()),
        ),
        None => d,
    }
}

fn inspector_chip(label: impl Into<SharedString>, fg: u32, bg: u32) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .py(px(1.))
        .corner_sm()
        .bg(rgb(bg))
        .type_role(TypeRole::Micro)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(fg))
        .child(label.into())
}

fn render_fk_rule_badges(
    on_delete: Option<&str>,
    on_update: Option<&str>,
    p: &Palette,
) -> Option<Div> {
    if on_delete.is_none() && on_update.is_none() {
        return None;
    }
    let badge = |prefix: &str, action: &str| {
        let upper = action.trim().to_ascii_uppercase();
        let (fg, bg) = if is_warning_fk_action(&upper) {
            warning_chip_colors(p)
        } else {
            fk_badge_colors(p)
        };
        inspector_chip(format!("{prefix} {upper}"), fg, bg)
    };
    Some(
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .when_some(on_delete, |d, act| d.child(badge("ON DELETE", act)))
            .when_some(on_update, |d, act| d.child(badge("ON UPDATE", act))),
    )
}

fn render_external_fk_card(
    idx: usize,
    ext: &ExternalFk,
    p: &Palette,
    mono: SharedString,
) -> Stateful<Div> {
    let target_prefix = ext
        .referenced_database
        .as_deref()
        .map_or_else(String::new, |db| format!("{db}."));
    let expr = format!(
        "{} → {target_prefix}{}.{}",
        ext.columns.join(", "),
        ext.referenced_table,
        ext.referenced_columns.join(", ")
    );
    let (ext_fg, ext_bg) = fk_badge_colors(p);
    div()
        .id(("er-ins-ext", idx))
        .p_2()
        .corner_md()
        .bg(rgb(p.panel))
        .border_1()
        .border_color(rgb(p.border))
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono)
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(expr),
                )
                .child(inspector_chip(tr("external"), ext_fg, ext_bg)),
        )
}

fn render_index_card(idx: &IndexInfo, p: &Palette, mono: SharedString) -> Div {
    let badge = if idx.is_primary {
        let (fg, bg) = pk_badge_colors(p);
        Some(("PK", fg, bg))
    } else if idx.is_unique {
        let (fg, bg) = warning_chip_colors(p);
        Some(("UNIQUE", fg, bg))
    } else {
        None
    };
    div()
        .px_2()
        .py_1p5()
        .corner_sm()
        .bg(rgb(p.panel))
        .border_1()
        .border_color(rgb(p.border))
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(idx.name.clone()),
                )
                .when_some(badge, |d, (lbl, fg, bg)| {
                    d.child(inspector_chip(lbl, fg, bg))
                }),
        )
        .child(
            div()
                .truncate()
                .font_family(mono)
                .type_role(TypeRole::Micro)
                .text_color(rgb(p.muted))
                .child(idx.columns.join(", ")),
        )
}

pub(crate) mod helpers {
    use super::*;

    pub(super) fn compute_search_matches(graph: &ErGraph, query: &str) -> Vec<String> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut ranked: Vec<(bool, String, String)> = graph
            .tables
            .iter()
            .filter(|t| {
                t.name.to_ascii_lowercase().contains(&q) || t.id.to_ascii_lowercase().contains(&q)
            })
            .map(|t| {
                let starts = t.name.to_ascii_lowercase().starts_with(&q);
                (!starts, t.name.to_ascii_lowercase(), t.id.clone())
            })
            .collect();
        ranked.sort();
        ranked.into_iter().map(|(_, _, id)| id).collect()
    }

    pub(super) fn step_er_zoom(zoom: f32, delta: f32) -> f32 {
        (((zoom + delta) * 20.0).round() / 20.0).clamp(ZOOM_MIN, ZOOM_MAX)
    }

    pub(super) fn screen_to_world(
        screen: (f32, f32),
        content_origin: (f32, f32),
        view_origin: (f32, f32),
        zoom: f32,
    ) -> Pt {
        let z = if zoom > 0.0 && zoom.is_finite() {
            zoom
        } else {
            1.0
        };
        Pt::new(
            (screen.0 - content_origin.0) / z + view_origin.0,
            (screen.1 - content_origin.1) / z + view_origin.1,
        )
    }

    pub(super) fn cardinality_short(c: Cardinality) -> &'static str {
        match c {
            Cardinality::One => "1",
            Cardinality::ZeroOrOne => "0..1",
            Cardinality::OneOrMany => "1..N",
            Cardinality::ZeroOrMany => "0..N",
        }
    }

    pub(super) fn relation_summary_phrase(
        child_name: &str,
        child_card: Cardinality,
        parent_name: &str,
        parent_card: Cardinality,
    ) -> String {
        let child = match child_card {
            Cardinality::One => trf!("Exactly one {table}", table = child_name),
            Cardinality::ZeroOrOne => trf!("Zero or one {table}", table = child_name),
            Cardinality::OneOrMany => trf!("One or many {table}", table = child_name),
            Cardinality::ZeroOrMany => trf!("Zero or many {table}", table = child_name),
        };
        let parent = match parent_card {
            Cardinality::One => trf!("exactly one {table}", table = parent_name),
            Cardinality::ZeroOrOne => trf!("zero or one {table}", table = parent_name),
            Cardinality::OneOrMany => trf!("one or many {table}", table = parent_name),
            Cardinality::ZeroOrMany => trf!("zero or many {table}", table = parent_name),
        };
        format!("{child} → {parent}")
    }

    pub(super) fn pk_badge_colors(p: &Palette) -> (u32, u32) {
        (p.on_accent, p.accent_fill)
    }

    pub(super) fn fk_badge_colors(p: &Palette) -> (u32, u32) {
        (p.muted, p.selected)
    }

    pub(super) fn warning_chip_colors(p: &Palette) -> (u32, u32) {
        (p.warning, composite(p.warning, ACCESS_PILL_ALPHA, p.panel))
    }

    pub(super) fn focus_pill_colors(p: &Palette) -> (u32, u32, u32) {
        (
            p.text,
            composite(p.staged, p.staged_bg_alpha, p.panel),
            composite(p.staged, p.staged_border_alpha, p.border),
        )
    }

    pub(super) fn selected_rel_row_bg(p: &Palette) -> u32 {
        composite(p.accent, ACCESS_PILL_ALPHA, p.panel)
    }

    pub(super) fn is_warning_fk_action(action: &str) -> bool {
        matches!(
            action.trim().to_ascii_uppercase().as_str(),
            "CASCADE" | "SET NULL" | "SET DEFAULT"
        )
    }

    pub(super) fn suggested_export_name(database: &str, schema: Option<&str>, ext: &str) -> String {
        let sanitize = |s: &str| {
            s.chars()
                .map(|c| match c {
                    '/' | '\\' | ':' | '\0' => '_',
                    _ => c,
                })
                .collect::<String>()
        };
        let db = sanitize(database);
        match schema.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => format!("{db}_{}_er.{ext}", sanitize(s)),
            None => format!("{db}_er.{ext}"),
        }
    }

    pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            std::fs::create_dir_all(dir)?;
        }
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("export");
        let tmp = path.with_file_name(format!(".{file_name}.tmp.{}", uuid::Uuid::new_v4()));
        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, path)
        })();
        if write_res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        write_res
    }

    pub(super) fn tilde_path(path: &Path) -> String {
        match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf))
        {
            Some(rest) => format!("~/{}", rest.display()),
            None => path.display().to_string(),
        }
    }

    pub(super) fn update_prefs_for_key(
        layouts: &ErLayoutHandle,
        key: &str,
        fallback_detail: DetailLevel,
        fallback_iso: bool,
        fallback_cluster: bool,
        mutate: impl FnOnce(&mut ErLayoutPrefs),
    ) {
        let existed = layouts.store().layouts.contains_key(key);
        layouts.update(key, |prefs| {
            if !existed {
                prefs.detail_level = fallback_detail;
                prefs.show_isolated = fallback_iso;
                prefs.cluster_colors = fallback_cluster;
            }
            mutate(prefs);
        });
    }

    pub(super) fn commit_card_drag_positions(
        pre_focus_positions: &mut HashMap<String, [f32; 2]>,
        saved_positions: &mut HashMap<String, [f32; 2]>,
        table_id: &str,
        new_pos: [f32; 2],
    ) {
        pre_focus_positions.insert(table_id.to_string(), new_pos);
        for (id, pos) in pre_focus_positions.iter() {
            saved_positions.entry(id.clone()).or_insert(*pos);
        }
        saved_positions.insert(table_id.to_string(), new_pos);
    }

    pub(super) fn should_schedule_next_frame(
        has_cards: bool,
        auto_fit: bool,
        has_pending_pan: bool,
        viewport: (f32, f32),
    ) -> bool {
        has_cards
            && (auto_fit || has_pending_pan)
            && (viewport.0 <= 0.0 || viewport.1 <= 0.0)
    }

    pub(super) fn effective_pan_viewport(
        viewport: (f32, f32),
        inspector_opening: bool,
    ) -> (f32, f32) {
        if inspector_opening && viewport.0 > 0.0 {
            ((viewport.0 - INSPECTOR_W).max(1.0), viewport.1)
        } else {
            viewport
        }
    }

    pub(super) fn compute_center_scroll_offset(
        card: &CardRect,
        view_origin: (f32, f32),
        zoom: f32,
        viewport: (f32, f32),
    ) -> (f32, f32) {
        let cx_content = (card.center_x() - view_origin.0) * zoom;
        let cy_content = (card.center_y() - view_origin.1) * zoom;
        (
            -(cx_content - viewport.0 * 0.5),
            -(cy_content - viewport.1 * 0.5),
        )
    }

    pub(super) fn should_show_schema_dropdown(
        available_schemas: &[String],
        schema_filter: Option<&str>,
    ) -> bool {
        !available_schemas.is_empty()
            && (available_schemas.len() > 1
                || schema_filter.is_some_and(|sf| sf != available_schemas[0].as_str()))
    }

    pub(super) fn schema_badge_label(
        database: &str,
        available_schemas: &[String],
        schema_filter: Option<&str>,
    ) -> String {
        let only = match available_schemas {
            [only] => Some(only.as_str()),
            _ => None,
        };
        let active = schema_filter.or(only);
        match active {
            Some(schema) if schema != database => format!("{database} · {schema}"),
            _ => database.to_string(),
        }
    }

    pub(super) fn visible_world_rect(
        viewport: (f32, f32),
        scroll_offset: (f32, f32),
        view_origin: (f32, f32),
        zoom: f32,
        margin_px: f32,
    ) -> (f32, f32, f32, f32) {
        let z = zoom.max(1e-3);
        let (vw, vh) = if viewport.0 > 0.0 && viewport.1 > 0.0 {
            viewport
        } else {
            (1440.0, 900.0)
        };
        let min_x = view_origin.0 + (-scroll_offset.0 - margin_px) / z;
        let max_x = view_origin.0 + (-scroll_offset.0 + vw + margin_px) / z;
        let min_y = view_origin.1 + (-scroll_offset.1 - margin_px) / z;
        let max_y = view_origin.1 + (-scroll_offset.1 + vh + margin_px) / z;
        (min_x, min_y, max_x, max_y)
    }

    pub(super) fn is_card_in_viewport(
        card: &CardRect,
        visible_world: (f32, f32, f32, f32),
    ) -> bool {
        card.x <= visible_world.2
            && card.right() >= visible_world.0
            && card.y <= visible_world.3
            && card.bottom() >= visible_world.1
    }

    pub(super) fn is_compact_lod(zoom: f32) -> bool {
        zoom < super::LOD_COMPACT_ZOOM
    }

    pub(super) fn default_detail_level_for(graph: &ErGraph) -> DetailLevel {
        if graph.tables.len() > super::SMALL_SCHEMA_ISOLATED_THRESHOLD {
            DetailLevel::KeysOnly
        } else {
            DetailLevel::AllColumns
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn er_header_folds_at_boundaries_and_keeps_more() {
        use super::ErHeaderControl::*;
        // All controls: 620 wide + 8 gaps of 4 = 652, plus 220 reserved.
        let (inline, overflow) = super::er_header_partition(872.0, false);
        assert!(overflow.is_empty() && inline.contains(&Schema));
        let (_, overflow) = super::er_header_partition(871.0, false);
        assert_eq!(overflow, vec![Schema]);
        for w in [0.0, 140.0, 300.0, 600.0] {
            let (inline, overflow) = super::er_header_partition(w, true);
            assert!(inline.contains(&More), "{w}");
            assert!(!overflow.contains(&More), "{w}");
        }
        let (inline, _) = super::er_header_partition(140.0, true);
        assert_eq!(inline, vec![More]);
    }
    use std::collections::HashMap;

    use manta_app::er::layout::{
        CardRect, LayoutMetrics, ZOOM_MAX, ZOOM_MIN, compute_layout, focus_subgraph,
        merge_saved_positions,
    };
    use manta_app::er::model::{
        Cardinality, DetailLevel, build_er_graph, collect_available_schemas, resolve_schema_filter,
    };
    use manta_app::ui::components::composite;
    use manta_app::ui::tokens::{DARK, ER_CLUSTER_SWATCHES, LIGHT, contrast, highlight_swatch_rgb};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, ForeignKeyInfo, ObjectSchema};

    use super::helpers::{
        atomic_write_bytes, commit_card_drag_positions, compute_center_scroll_offset,
        compute_search_matches, default_detail_level_for, effective_pan_viewport, fk_badge_colors,
        focus_pill_colors, is_card_in_viewport, is_compact_lod, is_warning_fk_action,
        pk_badge_colors, relation_summary_phrase, schema_badge_label, screen_to_world,
        selected_rel_row_bg, should_schedule_next_frame, should_show_schema_dropdown,
        step_er_zoom, suggested_export_name, visible_world_rect, warning_chip_colors,
    };

    fn tbl(name: &str, schema: Option<&str>) -> ObjectSchema {
        ObjectSchema {
            name: name.into(),
            schema: schema.map(str::to_string),
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "id".into(),
                data_type: "int4".into(),
                nullable: false,
                is_primary_key: true,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        }
    }

    #[test]
    fn collect_and_resolve_schemas_across_engines() {
        let pg_objs = vec![
            tbl("events", Some("audit")),
            tbl("users", Some("public")),
            tbl("orders", Some("public")),
            ObjectSchema {
                name: "v_summary".into(),
                schema: Some("reporting".into()),
                kind: "view".into(),
                columns: vec![],
                indexes: vec![],
                foreign_keys: vec![],
            },
        ];
        let schemas = collect_available_schemas(&pg_objs);
        assert_eq!(schemas, vec!["audit".to_string(), "public".to_string()]);
        assert_eq!(
            resolve_schema_filter(EngineKind::Postgres, None, &schemas),
            Some("public".to_string())
        );
        assert_eq!(
            resolve_schema_filter(EngineKind::Postgres, Some("audit".into()), &schemas),
            Some("audit".to_string())
        );

        let sqlite_objs = vec![tbl("users", Some("main")), tbl("orders", Some("main"))];
        let sqlite_schemas = collect_available_schemas(&sqlite_objs);
        assert_eq!(sqlite_schemas, vec!["main".to_string()]);
        assert_eq!(
            resolve_schema_filter(EngineKind::Sqlite, None, &sqlite_schemas),
            None
        );

        let mssql_objs = vec![tbl("events", Some("audit")), tbl("orders", Some("dbo"))];
        let mssql_schemas = collect_available_schemas(&mssql_objs);
        assert_eq!(
            resolve_schema_filter(EngineKind::MsSql, None, &mssql_schemas),
            Some("dbo".to_string())
        );
    }

    #[test]
    fn search_matches_rank_prefix_before_substring_and_include_isolated() {
        let objs = vec![
            tbl("admin_users", Some("public")),
            tbl("orders", Some("public")),
            tbl("users", Some("public")),
            ObjectSchema {
                name: "user_sessions".into(),
                schema: Some("public".into()),
                kind: "table".into(),
                columns: vec![
                    ColumnInfo {
                        name: "id".into(),
                        data_type: "int4".into(),
                        nullable: false,
                        is_primary_key: true,
                        default_value: None,
                        is_auto_generated: false,
                        origin: None,
                        is_generated: false,
                        on_update_expr: None,
                        enum_values: Vec::new(),
                    },
                    ColumnInfo {
                        name: "user_id".into(),
                        data_type: "int4".into(),
                        nullable: false,
                        is_primary_key: false,
                        default_value: None,
                        is_auto_generated: false,
                        origin: None,
                        is_generated: false,
                        on_update_expr: None,
                        enum_values: Vec::new(),
                    },
                ],
                indexes: vec![],
                foreign_keys: vec![ForeignKeyInfo {
                    name: None,
                    columns: vec!["user_id".into()],
                    referenced_table: "users".into(),
                    referenced_columns: vec!["id".into()],
                    referenced_database: None,
                    on_delete: None,
                    on_update: None,
                }],
            },
        ];
        let graph = build_er_graph(EngineKind::Postgres, "app", &objs, Some("public"));
        let matches = compute_search_matches(&graph, "user");
        assert_eq!(
            matches,
            vec![
                "public.user_sessions".to_string(),
                "public.users".to_string(),
                "public.admin_users".to_string(),
            ]
        );
        assert!(compute_search_matches(&graph, "   ").is_empty());
    }

    #[test]
    fn zoom_clamping_and_world_mapping_match_spec() {
        assert_eq!(step_er_zoom(0.25, -0.1), ZOOM_MIN);
        assert_eq!(step_er_zoom(0.25, 0.1), 0.35);
        assert_eq!(step_er_zoom(1.95, 0.1), ZOOM_MAX);
        assert_eq!(step_er_zoom(1.0, -0.1), 0.9);

        let pt = screen_to_world((250.0, 170.0), (50.0, 20.0), (100.0, 40.0), 0.5);
        assert!((pt.x - 500.0).abs() < 1e-4);
        assert!((pt.y - 340.0).abs() < 1e-4);
    }

    #[test]
    fn suggested_export_name_and_atomic_write_work() {
        assert_eq!(
            suggested_export_name("app", Some("public"), "png"),
            "app_public_er.png"
        );
        assert_eq!(suggested_export_name("shop", None, "svg"), "shop_er.svg");

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested").join("diagram.svg");
        atomic_write_bytes(&target, b"<svg/>").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"<svg/>");
        let leftovers: Vec<_> = std::fs::read_dir(target.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(leftovers.len(), 1);
    }

    #[test]
    fn relation_phrases_and_fk_action_warning_flags() {
        assert_eq!(
            relation_summary_phrase("orders", Cardinality::ZeroOrMany, "users", Cardinality::One),
            "Zero or many orders → exactly one users"
        );
        assert!(is_warning_fk_action("cascade"));
        assert!(is_warning_fk_action("SET NULL"));
        assert!(!is_warning_fk_action("RESTRICT"));
        assert!(!is_warning_fk_action("NO ACTION"));
    }

    #[test]
    fn wcag_aa_contrast_on_all_er_badges_and_chips() {
        for (theme_name, p) in [("dark", DARK), ("light", LIGHT)] {
            let (pk_fg, pk_bg) = pk_badge_colors(&p);
            let (fk_fg, fk_bg) = fk_badge_colors(&p);
            let (warn_fg, warn_bg) = warning_chip_colors(&p);
            let (focus_fg, focus_bg, _) = focus_pill_colors(&p);
            let rel_row_bg = selected_rel_row_bg(&p);
            let heading_count_bg = composite(p.muted, 0.15, p.sidebar2);

            let pairs = [
                ("pk_badge_and_chip", pk_fg, pk_bg),
                ("fk_badge_and_muted_chip", fk_fg, fk_bg),
                ("warning_fk_and_unique_chip", warn_fg, warn_bg),
                ("focus_pill_active", focus_fg, focus_bg),
                ("inspector_count_chip", p.text, heading_count_bg),
                ("selected_rel_row_text", p.text, rel_row_bg),
                ("selected_rel_row_type", p.muted, rel_row_bg),
                ("no_fk_info_chip", p.muted, p.panel),
                ("inspector_default_text", p.muted, p.sidebar2),
            ];
            for (label, fg, bg) in pairs {
                let ratio = contrast(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{theme_name} {label}: #{fg:06x} on #{bg:06x} contrast {ratio:.2} < 4.5"
                );
            }

            for (idx, swatch) in ER_CLUSTER_SWATCHES.iter().enumerate() {
                let header_bg = composite(highlight_swatch_rgb(*swatch), 0.14, p.thead);
                let ratio = contrast(p.text, header_bg);
                assert!(
                    ratio >= 4.5,
                    "{theme_name} cluster_header[{idx}]: #{:06x} on #{header_bg:06x} contrast {ratio:.2} < 4.5",
                    p.text
                );
            }
        }
    }

    fn tbl_with_fk(name: &str, fk_target: Option<&str>) -> ObjectSchema {
        let mut columns = vec![
            ColumnInfo {
                name: "id".into(),
                data_type: "int4".into(),
                nullable: false,
                is_primary_key: true,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            },
            ColumnInfo {
                name: "label".into(),
                data_type: "text".into(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            },
        ];
        let mut foreign_keys = Vec::new();
        if let Some(target) = fk_target {
            columns.push(ColumnInfo {
                name: format!("{target}_id"),
                data_type: "int4".into(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            });
            foreign_keys.push(ForeignKeyInfo {
                name: None,
                columns: vec![format!("{target}_id")],
                referenced_table: target.into(),
                referenced_columns: vec!["id".into()],
                referenced_database: None,
                on_delete: None,
                on_update: None,
            });
        }
        ObjectSchema {
            name: name.into(),
            schema: Some("public".into()),
            kind: "table".into(),
            columns,
            indexes: Vec::new(),
            foreign_keys,
        }
    }

    #[test]
    fn dragging_one_card_preserves_sugiyama_positions_across_detail_focus_and_refresh() {
        let objs = vec![
            tbl_with_fk("users", None),
            tbl_with_fk("orders", Some("users")),
            tbl_with_fk("order_items", Some("orders")),
            tbl_with_fk("shipments", Some("order_items")),
        ];
        let graph = build_er_graph(EngineKind::Postgres, "app", &objs, Some("public"));
        let metrics = LayoutMetrics::monospace_estimate();

        // 1. Initial auto-layout with empty saved positions.
        let mut saved: HashMap<String, [f32; 2]> = HashMap::new();
        let initial_auto = compute_layout(&graph, DetailLevel::AllColumns, true, &metrics);
        let initial_merged = merge_saved_positions(initial_auto, &saved);
        let orig_positions: HashMap<String, [f32; 2]> = initial_merged
            .cards
            .iter()
            .map(|(id, c)| (id.clone(), [c.x, c.y]))
            .collect();
        assert_eq!(orig_positions.len(), 4);

        // 2. Enter Focus on `public.orders` (hides `public.shipments`), keeping pre-focus positions.
        let mut pre_focus_positions = orig_positions.clone();
        let keep = focus_subgraph(&graph, "public.orders");
        assert!(!keep.contains("public.shipments"));

        // 3. Drag the single card `public.orders` while Focus is active.
        let dragged_pos = [777.0_f32, 333.0_f32];
        commit_card_drag_positions(
            &mut pre_focus_positions,
            &mut saved,
            "public.orders",
            dragged_pos,
        );

        // 4. Rebuild with DetailLevel::KeysOnly (with Focus exited):
        //    untouched 3 tables keep exact original Sugiyama coords, dragged table keeps dragged coord.
        let keys_auto = compute_layout(&graph, DetailLevel::KeysOnly, true, &metrics);
        let keys_merged = merge_saved_positions(keys_auto, &saved);
        assert_eq!(keys_merged.cards.len(), 4);
        for untouched in ["public.users", "public.order_items", "public.shipments"] {
            let card = keys_merged.card(untouched).unwrap();
            assert_eq!(
                [card.x, card.y],
                orig_positions[untouched],
                "{untouched} drifted after KeysOnly rebuild"
            );
        }
        let dragged_card = keys_merged.card("public.orders").unwrap();
        assert_eq!([dragged_card.x, dragged_card.y], dragged_pos);

        // 5. Refresh adding a 5th table (`payments` -> `orders`):
        //    existing 4 keep their exact positions and only `payments` is placed to the right.
        let mut objs_refresh = objs;
        objs_refresh.push(tbl_with_fk("payments", Some("orders")));
        let graph2 = build_er_graph(EngineKind::Postgres, "app", &objs_refresh, Some("public"));
        let auto2 = compute_layout(&graph2, DetailLevel::AllColumns, true, &metrics);
        let refreshed = merge_saved_positions(auto2, &saved);
        assert_eq!(refreshed.cards.len(), 5);
        for untouched in ["public.users", "public.order_items", "public.shipments"] {
            let card = refreshed.card(untouched).unwrap();
            assert_eq!([card.x, card.y], orig_positions[untouched]);
        }
        let orders2 = refreshed.card("public.orders").unwrap();
        assert_eq!([orders2.x, orders2.y], dragged_pos);
        let payments = refreshed.card("public.payments").unwrap();
        assert!(payments.x > orders2.right());
    }

    #[test]
    fn never_schedules_next_frame_when_canvas_has_no_cards() {
        assert!(!should_schedule_next_frame(false, true, false, (0.0, 0.0)));
        assert!(!should_schedule_next_frame(false, false, true, (0.0, 0.0)));
        assert!(!should_schedule_next_frame(false, true, true, (0.0, 0.0)));

        assert!(should_schedule_next_frame(true, true, false, (0.0, 0.0)));
        assert!(should_schedule_next_frame(true, false, true, (0.0, 0.0)));
        assert!(!should_schedule_next_frame(true, false, false, (0.0, 0.0)));
        assert!(!should_schedule_next_frame(true, true, true, (900.0, 600.0)));
    }

    #[test]
    fn search_pan_accounts_for_newly_opened_inspector_width() {
        let card = CardRect {
            table_id: "public.orders".into(),
            x: 400.0,
            y: 200.0,
            w: 200.0,
            h: 120.0,
        };
        let pre_inspector_vp = (1000.0, 700.0);

        let adjusted = effective_pan_viewport(pre_inspector_vp, true);
        assert_eq!(adjusted, (1000.0 - super::INSPECTOR_W, 700.0));

        let (ox, oy) = compute_center_scroll_offset(&card, (0.0, 0.0), 1.0, adjusted);
        // Card center is (500, 260); post-inspector canvas center is (370, 350) -> offset (-130, 90).
        assert!((ox - (-130.0)).abs() < 1e-4, "expected ox=-130, got {ox}");
        assert!((oy - 90.0).abs() < 1e-4, "expected oy=90, got {oy}");

        // Already-open inspector leaves viewport untouched and avoids negative widths on narrow panes.
        assert_eq!(effective_pan_viewport((740.0, 700.0), false), (740.0, 700.0));
        assert_eq!(effective_pan_viewport((200.0, 700.0), true), (1.0, 700.0));
        assert_eq!(effective_pan_viewport((0.0, 0.0), true), (0.0, 0.0));
    }

    #[test]
    fn schema_control_handles_single_and_view_only_schemas() {
        // Postgres: 1 table-bearing schema (`public`), user opened view-only schema (`reporting`).
        let pg_single = vec!["public".to_string()];
        assert!(should_show_schema_dropdown(&pg_single, Some("reporting")));
        assert!(!should_show_schema_dropdown(&pg_single, Some("public")));

        // Postgres: multi-schema always shows dropdown.
        let pg_multi = vec!["audit".to_string(), "public".to_string()];
        assert!(should_show_schema_dropdown(&pg_multi, Some("public")));

        // Postgres: 0 table-bearing schemas with active view-only schema (`reporting`).
        let empty: Vec<String> = Vec::new();
        assert!(!should_show_schema_dropdown(&empty, Some("reporting")));
        assert_eq!(
            schema_badge_label("app", &empty, Some("reporting")),
            "app · reporting"
        );
        assert_eq!(
            schema_badge_label("app", &pg_single, Some("public")),
            "app · public"
        );

        // SQLite / single-schema default (`schema_filter == None`) stays non-interactive badge.
        let sqlite = vec!["main".to_string()];
        assert!(!should_show_schema_dropdown(&sqlite, None));
        assert_eq!(schema_badge_label("main", &sqlite, None), "main");
        assert_eq!(schema_badge_label("local.db", &sqlite, None), "local.db · main");
    }

    #[test]
    fn visible_world_rect_and_card_culling_filter_offscreen_cards() {
        let vis = visible_world_rect((1000.0, 700.0), (-500.0, -300.0), (0.0, 0.0), 1.0, 200.0);
        assert_eq!(vis, (300.0, 100.0, 1700.0, 1200.0));

        let offscreen_left = CardRect {
            table_id: "left".into(),
            x: 40.0,
            y: 200.0,
            w: 200.0,
            h: 100.0,
        };
        let onscreen = CardRect {
            table_id: "mid".into(),
            x: 600.0,
            y: 400.0,
            w: 220.0,
            h: 120.0,
        };
        let offscreen_right = CardRect {
            table_id: "right".into(),
            x: 2000.0,
            y: 400.0,
            w: 200.0,
            h: 100.0,
        };
        assert!(!is_card_in_viewport(&offscreen_left, vis));
        assert!(is_card_in_viewport(&onscreen, vis));
        assert!(!is_card_in_viewport(&offscreen_right, vis));

        // Unmeasured viewport falls back to a sensible window rather than culling everything.
        let fallback = visible_world_rect((0.0, 0.0), (0.0, 0.0), (0.0, 0.0), 1.0, 200.0);
        assert!(is_card_in_viewport(&offscreen_left, fallback));
    }

    #[test]
    fn large_schema_defaults_to_keys_only_and_lod_triggers_below_threshold() {
        assert!(is_compact_lod(0.25));
        assert!(!is_compact_lod(0.30));
        assert!(!is_compact_lod(0.45));
        assert!(!is_compact_lod(1.0));

        let make_tables = |n: usize| -> Vec<ObjectSchema> {
            (0..n).map(|i| tbl(&format!("t_{i}"), None)).collect()
        };
        let small = build_er_graph(EngineKind::Sqlite, "db", &make_tables(10), None);
        let large = build_er_graph(EngineKind::Sqlite, "db", &make_tables(60), None);
        assert_eq!(default_detail_level_for(&small), DetailLevel::AllColumns);
        assert_eq!(default_detail_level_for(&large), DetailLevel::KeysOnly);
    }
}
