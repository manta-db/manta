//! Read-only, virtualized grids for [`QueryResult`]:
//! - [`ResultGrid::new_compact`]: bare grid for ApprovalCard `--preview` tables (zero chrome).
//! - [`ResultGrid::new_tab`]: full Result tab view with `ViewToolbar`, wide-column controls,
//!   keyboard navigation (`QUERY_RESULT_GRID`), `RightDock` read-only `CellInspector`,
//!   `Export`, and `StatusFooter`.
//! - [`ResultGridState`] / [`ResultGridHost`]: shared interactive wide-grid engine reused by both
//!   [`ResultGrid`] (`Tab` mode) and [`super::query_editor::QueryView`].

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use manta_app::ui::menu::{DropdownMenuExt as _, Menu, MenuItem};
use manta_app::ui::components::popover_frame;
use gpui_kit::component::input::{
    Editor, EditorState, Escape, Input, InputEvent, InputState,
};
use gpui_kit::component::popover::Popover;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::export::dialog::ExportOrigin;
use manta_app::fk_nav::FkTarget;
use manta_app::form::engine_label;
use manta_app::grid::{
    ResolvedColumns, SelectionStats, compute_selection_stats, nudge_column_order,
    find_cells_visible, reorder_column_layout, resolve_columns, row_number_column_width_with_metrics,
    scroll_x_to_reveal_resolved, unhide_and_reveal_column,
};
use manta_app::grid_copy::{
    CopyFormat, ResultTextMode, format_cell, format_in_list, format_rows_with_col,
    format_selection, range_in_col, render_result_text,
};
use manta_app::rich_value::{RichKind, classify_column};
use manta_app::grid_filter::HighlightColor;
use manta_app::row_ops::{CellEdits, GridSelection};
use manta_app::table_prefs::ColumnLayoutPrefs;
use manta_app::ui::chrome::{
    TypeStyleExt as _, empty_state, partition_toolbar_actions, pane_footer_frame,
};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, focus_on_press, ghost_button, icon_button,
};
use manta_app::ui::shortcuts::{
    CloseOverlay, CopyGridCell, ExtendSelectionDown, ExtendSelectionLeft, ExtendSelectionRight,
    ExtendSelectionUp, FindInGrid, PeekReference, QUERY_RESULT_GRID, SelectAllGridCells,
    SelectCellDown, SelectCellLeft, SelectCellRight, SelectCellUp, ToggleInspector,
};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, ui_scale_factor,
};
use manta_app::ui::tokens::{
    DEFAULT_MONO_FONT_SIZE, GridDensity, GridMetrics, TypeRole, highlight_tint,
};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{ColumnInfo, ObjectSchema, QueryResult, Value};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;

use crate::Services;
use crate::views::cell_inspector::{
    CellInspector, CellInspectorEvent, FieldState, InspectorSnapshot, InspectorTab,
    InspectorTarget, ReferencingSnapshot,
};
use crate::views::data_grid::{
    self, BodyCellOptions, COPIED_FEEDBACK_DELAY, ColumnPopoverItem, ColumnsPopover,
    ColumnsPopoverEvent, GridFrameState, HeaderResizeCallbacks, PinnedGridZone, WheelGlide,
    auto_fit_column_width_with_metrics, column_popover_items, column_widths_with_metrics,
    quick_stats_pill, selection_col_index,
};
use crate::views::HoistedModalChanged;
use crate::views::export_controller::{ExportController, ExportSource};
use crate::views::export_dialog::ExportDialog;
use crate::views::tabular_grid::{RequestCompactDensity, RequestInspectorToggle};

/// Display mode of a [`ResultGrid`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultGridMode {
    /// Bare `data_grid::frame_resolved` for ApprovalCard `--preview` tables (no toolbar/footer).
    Compact,
    /// Standalone `TabKind::Result` tab with `ViewToolbar`, wide-column controls, `StatusFooter`,
    /// and `RightDock` `CellInspector`.
    Tab,
}

impl ResultGridMode {
    /// Whether this mode renders toolbar, footer, and inspector chrome.
    pub const fn shows_chrome(self) -> bool {
        matches!(self, Self::Tab)
    }
}

/// Host abstraction shared between [`ResultGrid`] (`Tab` mode) and [`super::query_editor::QueryView`].
pub(crate) trait ResultGridHost: Sized + Render + 'static {
    fn result_data(&self) -> Option<&QueryResult>;
    fn grid_state(&self) -> &ResultGridState;
    fn grid_state_mut(&mut self) -> &mut ResultGridState;
    fn engine(&self) -> EngineKind;
    fn access(&self) -> AccessMode;
    fn database(&self) -> &str;
    fn on_grid_status(&mut self, msg: String, cx: &mut Context<Self>);
    fn on_inspector_toggle(&mut self, req: RequestInspectorToggle, cx: &mut Context<Self>);

    fn cell_fk_target(&self, _row: usize, _col: usize) -> Option<FkTarget> {
        None
    }

    fn row_schema(&self, _result: &QueryResult) -> Option<ObjectSchema> {
        None
    }

    fn open_fk_popover(&mut self, _r: usize, _c: usize, _target: FkTarget, _cx: &mut Context<Self>) {
    }

    fn render_cell_popover(
        &self,
        _r: usize,
        _c: usize,
        cell_el: AnyElement,
        _cell_id: usize,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        cell_el
    }

    fn open_jump(&mut self, _target: FkTarget, _cx: &mut Context<Self>) {}

    fn peek_selected(&mut self, _cx: &mut Context<Self>) {}

    fn on_grid_escape(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.grid_state().columns_popover_open {
            let focus = self.grid_state().grid_focus.clone();
            self.grid_state_mut().columns_popover_open = false;
            focus.focus(_window, cx);
            cx.notify();
            return true;
        }
        if self.grid_state().inspector_open {
            self.on_inspector_toggle(RequestInspectorToggle::Close, cx);
            return true;
        }
        false
    }
}

pub(crate) fn grid_metrics(cx: &App) -> GridMetrics {
    current_ui_prefs(cx)
        .grid_density
        .metrics(mono_font_size(cx), ui_scale_factor(cx))
}

/// Shared wide-column layout, keyboard selection, `ColumnsPopover`, and read-only `CellInspector`
/// state for interactive query result grids.
pub(crate) struct ResultGridState {
    pub sampled_widths: RefCell<Vec<f32>>,
    pub sampled_metrics: Cell<GridMetrics>,
    pub col_signature: Vec<String>,
    pub col_prefs: ColumnLayoutPrefs,
    pub list_scroll: UniformListScrollHandle,
    pub pinned_list_scroll: UniformListScrollHandle,
    pub wheel: WheelGlide,
    pub h_scroll: ScrollHandle,
    pub grid_viewport_width: Rc<Cell<Pixels>>,
    pub selection: GridSelection,
    pub selected_cell: Option<(usize, usize)>,
    pub context_cell: Option<(usize, usize)>,
    pub visible_tones: Rc<RefCell<HashMap<usize, data_grid::RowTone>>>,
    pub grid_focus: FocusHandle,
    pub columns_popover: Entity<ColumnsPopover>,
    pub columns_popover_open: bool,
    pub inspector: Entity<CellInspector>,
    pub inspector_open: bool,
    pub inspector_dirty: bool,
    /// Read-only Find bar (Ctrl+F); `None` while closed.
    pub find: Option<ResultFind>,
    /// Grid or a JSON/CSV/XML text view of the whole result; per tab, not persisted.
    pub text_mode: ResultTextMode,
    /// Read-only editor for the text view, created on the first switch away from Grid.
    pub text_view: Option<Entity<EditorState>>,
    /// The text view no longer matches the result, mode or column layout.
    pub text_stale: bool,
    _subscriptions: Vec<Subscription>,
}

/// Find over the loaded result rows; matches are visible cells in reading order.
pub(crate) struct ResultFind {
    query: Entity<InputState>,
    matches: Vec<(usize, usize)>,
    match_set: HashSet<(usize, usize)>,
    current: usize,
    _subscription: Subscription,
}

impl ResultGridState {
    pub fn new<V: ResultGridHost>(
        initial_result: Option<&QueryResult>,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        let m = grid_metrics(cx);
        let sampled_widths = initial_result
            .map(|r| {
                column_widths_with_metrics(r, m)
                    .into_iter()
                    .map(f32::from)
                    .collect()
            })
            .unwrap_or_default();
        let columns_popover = cx.new(|cx| ColumnsPopover::new(Vec::new(), window, cx));
        let inspector = cx.new(|cx| CellInspector::new(window, cx));
        let col_sub = cx.subscribe_in(
            &columns_popover,
            window,
            |host: &mut V, _, event: &ColumnsPopoverEvent, window, cx| {
                handle_columns_popover_event(host, event, window, cx);
            },
        );
        let insp_sub = cx.subscribe_in(
            &inspector,
            window,
            |host: &mut V, _, event: &CellInspectorEvent, window, cx| {
                handle_inspector_event(host, event, window, cx);
            },
        );
        let state = Self {
            sampled_widths: RefCell::new(sampled_widths),
            sampled_metrics: Cell::new(m),
            col_signature: initial_result
                .map(|r| r.columns.iter().map(|c| c.name.clone()).collect())
                .unwrap_or_default(),
            col_prefs: ColumnLayoutPrefs::default(),
            list_scroll: UniformListScrollHandle::new(),
            pinned_list_scroll: UniformListScrollHandle::new(),
            wheel: WheelGlide::default(),
            h_scroll: ScrollHandle::new(),
            grid_viewport_width: Rc::new(Cell::new(px(0.))),
            selection: GridSelection::default(),
            selected_cell: None,
            context_cell: None,
            visible_tones: Rc::default(),
            grid_focus: cx.focus_handle(),
            columns_popover,
            columns_popover_open: false,
            inspector,
            inspector_open: false,
            inspector_dirty: initial_result.is_some(),
            find: None,
            text_mode: ResultTextMode::Grid,
            text_view: None,
            text_stale: true,
            _subscriptions: vec![col_sub, insp_sub],
        };
        if let Some(result) = initial_result {
            let resolved = resolve_columns(
                &result.columns,
                &state.sampled_widths.borrow(),
                &state.col_prefs,
                960.0,
                gutter_px_for(result, m),
            );
            let items = column_popover_items(&result.columns, &state.col_prefs, &resolved);
            state
                .columns_popover
                .update(cx, |pop, cx| pop.set_columns(items, cx));
        }
        state
    }

    fn ensure_sampled_widths(&self, result: &QueryResult, m: GridMetrics) {
        if self.sampled_metrics.get() != m
            || self.sampled_widths.borrow().len() != result.columns.len()
        {
            let widths = column_widths_with_metrics(result, m)
                .into_iter()
                .map(f32::from)
                .collect();
            *self.sampled_widths.borrow_mut() = widths;
            self.sampled_metrics.set(m);
        }
    }

    pub fn effective_grid_viewport_px(&self, window: &Window) -> f32 {
        self.measured_grid_viewport_px_or((f32::from(window.viewport_size().width) - 260.0).max(320.0))
    }

    /// The measured grid width, or `fallback` before the first measure (a header has no `Window`).
    pub fn measured_grid_viewport_px_or(&self, fallback: f32) -> f32 {
        let measured = f32::from(self.grid_viewport_width.get());
        if measured > 0.0 { measured } else { fallback }
    }

    pub fn resolve(
        &self,
        result: &QueryResult,
        viewport_px: f32,
        m: GridMetrics,
    ) -> ResolvedColumns {
        self.ensure_sampled_widths(result, m);
        resolve_columns(
            &result.columns,
            &self.sampled_widths.borrow(),
            &self.col_prefs,
            viewport_px,
            gutter_px_for(result, m),
        )
    }

    pub fn resolve_fallback(&self, result: &QueryResult, m: GridMetrics) -> ResolvedColumns {
        let measured = f32::from(self.grid_viewport_width.get());
        let viewport_px = if measured > 0.0 { measured } else { 960.0 };
        self.resolve(result, viewport_px, m)
    }

    pub fn visible_reading_order(&self, result: &QueryResult, m: GridMetrics) -> Vec<usize> {
        let resolved = self.resolve_fallback(result, m);
        resolved
            .pinned_indices
            .into_iter()
            .chain(resolved.scroll_indices)
            .collect()
    }

    pub fn effective_scroll_viewport_px(
        &self,
        result: &QueryResult,
        resolved: &ResolvedColumns,
        window: &Window,
        m: GridMetrics,
    ) -> f32 {
        let bounds_w = f32::from(self.h_scroll.bounds().size.width);
        if bounds_w > 0.0 {
            return bounds_w;
        }
        (self.effective_grid_viewport_px(window)
            - gutter_px_for(result, m)
            - resolved.pinned_total_px)
            .max(1.0)
    }

    pub fn selection_stats(&self, result: &QueryResult, m: GridMetrics) -> Option<SelectionStats> {
        let fallback_col = self.visible_reading_order(result, m).into_iter().next();
        compute_result_selection_stats(result, &self.selection, self.selected_cell, fallback_col)
    }
}

pub(crate) fn compute_result_selection_stats(
    result: &QueryResult,
    selection: &GridSelection,
    selected_cell: Option<(usize, usize)>,
    fallback_col: Option<usize>,
) -> Option<SelectionStats> {
    if selection.len() < 2 || result.columns.is_empty() {
        return None;
    }
    let col_idx = selection_col_index(
        result.columns.len(),
        selected_cell.map(|(_, c)| c),
        fallback_col,
    )?;
    let col_name = &result.columns[col_idx].name;
    let values = selection
        .rows()
        .into_iter()
        .filter_map(|r| result.rows.get(r).and_then(|row| row.get(col_idx)));
    compute_selection_stats(col_name, values)
}

fn gutter_px_for(result: &QueryResult, m: GridMetrics) -> f32 {
    row_number_column_width_with_metrics(1, result.rows.len(), 0, m)
}

pub(crate) fn on_new_result<V: ResultGridHost>(
    host: &mut V,
    result: &QueryResult,
    cx: &mut Context<V>,
) {
    let m = grid_metrics(cx);
    let sampled: Vec<f32> = column_widths_with_metrics(result, m)
        .into_iter()
        .map(f32::from)
        .collect();
    let new_sig: Vec<String> = result.columns.iter().map(|c| c.name.clone()).collect();
    let grid = host.grid_state_mut();
    if grid.col_signature != new_sig {
        grid.col_prefs = ColumnLayoutPrefs::default();
        grid.col_signature = new_sig;
    }
    *grid.sampled_widths.borrow_mut() = sampled;
    grid.sampled_metrics.set(m);
    grid.selection.clear();
    grid.selected_cell = None;
    grid.context_cell = None;
    grid.visible_tones.borrow_mut().clear();
    grid.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
    grid.pinned_list_scroll
        .scroll_to_item(0, ScrollStrategy::Top);
    grid.inspector_dirty = true;
    let resolved = grid.resolve_fallback(result, m);
    let items = column_popover_items(&result.columns, &grid.col_prefs, &resolved);
    grid.columns_popover
        .update(cx, |pop, cx| pop.set_columns(items, cx));
    grid.text_stale = true;
    refresh_find(host, cx);
}

pub(crate) fn on_cleared_result<V: ResultGridHost>(host: &mut V, cx: &mut Context<V>) {
    let grid = host.grid_state_mut();
    grid.sampled_widths.borrow_mut().clear();
    grid.selection.clear();
    grid.selected_cell = None;
    grid.context_cell = None;
    grid.visible_tones.borrow_mut().clear();
    grid.columns_popover_open = false;
    grid.inspector_dirty = true;
    grid.find = None;
    grid.text_stale = true;
    grid.columns_popover
        .update(cx, |pop, cx| pop.set_columns(Vec::new(), cx));
}

/// Switches between the grid and a read-only JSON/CSV/XML text view of the whole result.
pub(crate) fn set_text_mode<V: ResultGridHost>(
    host: &mut V,
    mode: ResultTextMode,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let grid = host.grid_state_mut();
    if grid.text_mode == mode {
        return;
    }
    grid.text_mode = mode;
    if mode != ResultTextMode::Grid {
        let editor = grid
            .text_view
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    let mut editor = EditorState::new(window, cx);
                    // Keeps focus, selection, copy and search; rejects typing.
                    editor.set_readonly(true, cx);
                    editor
                })
            })
            .clone();
        let language = if mode == ResultTextMode::Json { "json" } else { "text" };
        editor.update(cx, |e, cx| {
            e.set_highlighter(language, cx);
            e.focus(window, cx);
        });
        grid.text_stale = true;
    } else {
        grid.grid_focus.focus(window, cx);
    }
    cx.notify();
}

/// Regenerates the text view from the result and the grid's visible column order when stale.
/// Call from `render` (it needs the `Window`).
pub(crate) fn sync_text_view<V: ResultGridHost>(
    host: &mut V,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let grid = host.grid_state();
    if grid.text_mode == ResultTextMode::Grid || !grid.text_stale {
        return;
    }
    let Some(editor) = grid.text_view.clone() else {
        return;
    };
    let text = match host.result_data() {
        Some(result) => {
            let order = grid.visible_reading_order(result, grid_metrics(cx));
            render_result_text(grid.text_mode, &result.columns, &result.rows, &order)
        }
        None => String::new(),
    };
    host.grid_state_mut().text_stale = false;
    editor.update(cx, |e, cx| e.set_value(text, window, cx));
}

/// The `Grid | JSON | CSV | XML` segmented switch.
pub(crate) fn render_text_mode_switch<V: ResultGridHost>(
    host: &V,
    id: &'static str,
    cx: &mut Context<V>,
) -> AnyElement {
    let current = host.grid_state().text_mode;
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_0p5()
        .children(
            [
                (ResultTextMode::Grid, mark("Grid"), tr("Show results as a grid")),
                (ResultTextMode::Json, "JSON", tr("Show results as JSON")),
                (ResultTextMode::Csv, "CSV", tr("Show results as CSV")),
                (ResultTextMode::Xml, "XML", tr("Show results as XML")),
            ]
            .into_iter()
            .map(|(mode, label, tip)| {
                ghost_button(SharedString::from(format!("{id}-text-mode-{label}")), tr(label), None)
                    .flex_none()
                    .selected(current == mode)
                    .tooltip(tip)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        set_text_mode(this, mode, window, cx);
                    }))
            }),
        )
        .into_any_element()
}

/// The read-only text view body; [`sync_text_view`] fills it during `render`.
pub(crate) fn render_text_view<V: ResultGridHost>(host: &V, cx: &mut Context<V>) -> AnyElement {
    let p = palette(cx);
    match &host.grid_state().text_view {
        Some(editor) => div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(rgb(p.panel))
            .child(Editor::new(editor).readonly(true).bordered(false).size_full())
            .into_any_element(),
        None => div().into_any_element(),
    }
}

pub(crate) fn open_find<V: ResultGridHost>(host: &mut V, window: &mut Window, cx: &mut Context<V>) {
    if host.result_data().is_none_or(|r| r.columns.is_empty()) {
        return;
    }
    if host.grid_state().find.is_none() {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find in results…")));
        let subscription = cx.subscribe_in(
            &query,
            window,
            |host: &mut V, _, e: &InputEvent, window, cx| match e {
                InputEvent::Change => {
                    refresh_find(host, cx);
                    if let Some(find) = &mut host.grid_state_mut().find {
                        find.current = 0;
                    }
                    reveal_find_match(host, window, cx);
                }
                InputEvent::PressEnter { shift, .. } => {
                    step_find(host, if *shift { -1 } else { 1 }, window, cx)
                }
                _ => {}
            },
        );
        host.grid_state_mut().find = Some(ResultFind {
            query,
            matches: Vec::new(),
            match_set: HashSet::new(),
            current: 0,
            _subscription: subscription,
        });
    }
    if let Some(find) = &host.grid_state().find {
        find.query.update(cx, |input, cx| input.focus(window, cx));
    }
    cx.notify();
}

fn close_find<V: ResultGridHost>(host: &mut V, window: &mut Window, cx: &mut Context<V>) {
    let grid = host.grid_state_mut();
    grid.find = None;
    grid.grid_focus.focus(window, cx);
    cx.notify();
}

/// Recomputes the matches over the visible columns of the current result.
fn refresh_find<V: ResultGridHost>(host: &mut V, cx: &App) {
    let Some(find) = &host.grid_state().find else {
        return;
    };
    let needle = find.query.read(cx).value().to_string();
    let matches = match host.result_data() {
        Some(result) => {
            let order = host.grid_state().visible_reading_order(result, grid_metrics(cx));
            find_cells_visible(result, &CellEdits::default(), &[], &order, &needle)
        }
        None => Vec::new(),
    };
    if let Some(find) = &mut host.grid_state_mut().find {
        find.match_set = matches.iter().copied().collect();
        find.matches = matches;
        if find.current >= find.matches.len() {
            find.current = 0;
        }
    }
}

fn step_find<V: ResultGridHost>(
    host: &mut V,
    delta: isize,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let Some(find) = &mut host.grid_state_mut().find else {
        return;
    };
    let len = find.matches.len() as isize;
    if len == 0 {
        return;
    }
    find.current = (find.current as isize + delta).rem_euclid(len) as usize;
    reveal_find_match(host, window, cx);
}

/// Selects and scrolls to the current match, keeping the keyboard in the find box.
fn reveal_find_match<V: ResultGridHost>(host: &mut V, window: &mut Window, cx: &mut Context<V>) {
    let Some(find) = &host.grid_state().find else {
        return;
    };
    let query = find.query.clone();
    if let Some(&(r, c)) = find.matches.get(find.current) {
        select_cell(host, r, c, window, cx);
        reveal_and_unhide_column(host, c, window, cx);
        let grid = host.grid_state_mut();
        grid.wheel.cancel();
        grid.list_scroll.scroll_to_item(r, ScrollStrategy::Nearest);
        grid.pinned_list_scroll
            .scroll_to_item(r, ScrollStrategy::Nearest);
        query.update(cx, |input, cx| input.focus(window, cx));
    }
    cx.notify();
}

fn render_find_bar<V: ResultGridHost>(host: &V, cx: &mut Context<V>) -> Option<Div> {
    let find = host.grid_state().find.as_ref()?;
    let p = palette(cx);
    let count = match find.matches.len() {
        _ if find.query.read(cx).value().is_empty() => String::new(),
        0 => tr("No matches").to_string(),
        n => trf!("{current} of {total}", current = find.current + 1, total = n),
    };
    Some(
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(rgb(p.border))
            .type_role(TypeRole::Secondary)
            .child(
                div()
                    .w(px(200.))
                    .child(Input::new(&find.query).manta_input(InputSize::Regular)),
            )
            .child(div().min_w(px(64.)).text_color(rgb(p.muted)).child(count))
            .child(
                icon_button("find-prev", IconName::ArrowUp, tr("Previous match (Shift+Enter)"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        step_find(this, -1, window, cx)
                    })),
            )
            .child(
                icon_button("find-next", IconName::ArrowDown, tr("Next match (Enter)")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| step_find(this, 1, window, cx)),
                ),
            )
            .child(div().flex_1())
            .child(
                icon_button("find-close", IconName::Close, tr("Close (Esc)")).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| close_find(this, window, cx),
                )),
            ),
    )
}

pub(crate) fn sync_columns_popover<V: ResultGridHost>(host: &mut V, cx: &mut Context<V>) {
    host.grid_state_mut().text_stale = true;
    let m = grid_metrics(cx);
    let items: Vec<ColumnPopoverItem> = match host.result_data() {
        Some(result) => {
            let grid = host.grid_state();
            let resolved = grid.resolve_fallback(result, m);
            column_popover_items(&result.columns, &grid.col_prefs, &resolved)
        }
        None => Vec::new(),
    };
    host.grid_state()
        .columns_popover
        .update(cx, |pop, cx| pop.set_columns(items, cx));
}

pub(crate) fn toggle_column_visible<V: ResultGridHost>(
    host: &mut V,
    col_name: &str,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    let resolved = host.grid_state().resolve_fallback(result, grid_metrics(cx));
    let visible_count = resolved.pinned_indices.len() + resolved.scroll_indices.len();
    let grid = host.grid_state_mut();
    if let Some(pos) = grid.col_prefs.hidden.iter().position(|n| n == col_name) {
        grid.col_prefs.hidden.remove(pos);
    } else if visible_count > 1 {
        grid.col_prefs.hidden.push(col_name.to_string());
    } else {
        return;
    }
    sync_columns_popover(host, cx);
    cx.notify();
}

pub(crate) fn toggle_column_pin<V: ResultGridHost>(
    host: &mut V,
    col_name: &str,
    cx: &mut Context<V>,
) {
    let grid = host.grid_state_mut();
    if let Some(pos) = grid.col_prefs.pinned.iter().position(|n| n == col_name) {
        grid.col_prefs.pinned.remove(pos);
    } else {
        grid.col_prefs.hidden.retain(|n| n != col_name);
        grid.col_prefs.pinned.push(col_name.to_string());
    }
    sync_columns_popover(host, cx);
    cx.notify();
}

pub(crate) fn reorder_columns<V: ResultGridHost>(
    host: &mut V,
    dragged_name: &str,
    target_name: &str,
    insert_after: bool,
    target_in_pinned: bool,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    let columns = result.columns.clone();
    let grid = host.grid_state_mut();
    if !reorder_column_layout(
        &mut grid.col_prefs,
        &columns,
        dragged_name,
        target_name,
        insert_after,
        target_in_pinned,
    ) {
        return;
    }
    sync_columns_popover(host, cx);
    cx.notify();
}

pub(crate) fn nudge_column<V: ResultGridHost>(
    host: &mut V,
    col_name: &str,
    delta: isize,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    let columns = result.columns.clone();
    let grid = host.grid_state_mut();
    if !nudge_column_order(&mut grid.col_prefs, &columns, col_name, delta) {
        return;
    }
    sync_columns_popover(host, cx);
    cx.notify();
}

pub(crate) fn hide_column<V: ResultGridHost>(
    host: &mut V,
    col_name: &str,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    let resolved = host.grid_state().resolve_fallback(result, grid_metrics(cx));
    let visible_count = resolved.pinned_indices.len() + resolved.scroll_indices.len();
    let grid = host.grid_state_mut();
    if visible_count <= 1 || grid.col_prefs.hidden.iter().any(|n| n == col_name) {
        return;
    }
    grid.col_prefs.hidden.push(col_name.to_string());
    sync_columns_popover(host, cx);
    cx.notify();
}

pub(crate) fn reset_column_width<V: ResultGridHost>(
    host: &mut V,
    col_name: &str,
    cx: &mut Context<V>,
) {
    if host
        .grid_state_mut()
        .col_prefs
        .widths
        .remove(col_name)
        .is_some()
    {
        sync_columns_popover(host, cx);
        cx.notify();
    }
}

pub(crate) fn reveal_and_unhide_column<V: ResultGridHost>(
    host: &mut V,
    col: usize,
    window: &Window,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data().cloned() else {
        return;
    };
    if col >= result.columns.len() {
        return;
    }
    let m = grid_metrics(cx);
    let grid = host.grid_state_mut();
    let viewport_px = grid.effective_grid_viewport_px(window);
    let gutter_px = gutter_px_for(&result, m);
    grid.ensure_sampled_widths(&result, m);
    let scrolled = -f32::from(grid.h_scroll.offset().x);
    let approx_scroll_vp = {
        let bounds_w = f32::from(grid.h_scroll.bounds().size.width);
        if bounds_w > 0.0 {
            bounds_w
        } else {
            (viewport_px - gutter_px).max(1.0)
        }
    };
    let (changed, resolved, _) = {
        let sampled = grid.sampled_widths.borrow();
        unhide_and_reveal_column(
            &result.columns,
            &sampled,
            &mut grid.col_prefs,
            col,
            viewport_px,
            gutter_px,
            scrolled,
            approx_scroll_vp,
        )
    };
    let scroll_vp = grid.effective_scroll_viewport_px(&result, &resolved, window, m);
    let offset = grid.h_scroll.offset();
    let cur_scrolled = -f32::from(offset.x);
    if let Some(target_x) = scroll_x_to_reveal_resolved(&resolved, col, cur_scrolled, scroll_vp)
        && target_x != cur_scrolled
    {
        grid.h_scroll.set_offset(point(px(-target_x), offset.y));
    }
    if changed {
        sync_columns_popover(host, cx);
    }
}

pub(crate) fn jump_to_column<V: ResultGridHost>(
    host: &mut V,
    col: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let Some((col_len, has_rows, cur_row)) = host.result_data().map(|r| {
        (
            r.columns.len(),
            !r.rows.is_empty(),
            host.grid_state().selected_cell.map(|(row, _)| row),
        )
    }) else {
        return;
    };
    if col >= col_len {
        return;
    }
    reveal_and_unhide_column(host, col, window, cx);
    let target_row = cur_row.or_else(|| has_rows.then_some(0));
    if let Some(r) = target_row {
        select_cell(host, r, col, window, cx);
    }
    let grid = host.grid_state_mut();
    grid.columns_popover_open = false;
    grid.grid_focus.focus(window, cx);
    cx.notify();
}

pub(crate) fn handle_columns_popover_event<V: ResultGridHost>(
    host: &mut V,
    event: &ColumnsPopoverEvent,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    match event {
        ColumnsPopoverEvent::ToggleVisible(name) => toggle_column_visible(host, name, cx),
        ColumnsPopoverEvent::TogglePin(name) => toggle_column_pin(host, name, cx),
        ColumnsPopoverEvent::MoveColumnUp(name) => nudge_column(host, name, -1, cx),
        ColumnsPopoverEvent::MoveColumnDown(name) => nudge_column(host, name, 1, cx),
        ColumnsPopoverEvent::ShowAll => {
            let grid = host.grid_state_mut();
            if !grid.col_prefs.hidden.is_empty() {
                grid.col_prefs.hidden.clear();
                sync_columns_popover(host, cx);
                cx.notify();
            }
        }
        ColumnsPopoverEvent::PinPrimaryKeys => {
            let Some(result) = host.result_data() else {
                return;
            };
            let pk_names: Vec<String> = result
                .columns
                .iter()
                .filter(|c| c.is_primary_key)
                .map(|c| c.name.clone())
                .collect();
            if pk_names.is_empty() {
                return;
            }
            let grid = host.grid_state_mut();
            let mut next_pinned = pk_names.clone();
            for existing in &grid.col_prefs.pinned {
                if !next_pinned.iter().any(|p| p == existing) {
                    next_pinned.push(existing.clone());
                }
            }
            grid.col_prefs.pinned = next_pinned;
            grid.col_prefs
                .hidden
                .retain(|h| !pk_names.iter().any(|p| p == h));
            sync_columns_popover(host, cx);
            cx.notify();
        }
        ColumnsPopoverEvent::HideAllNullOnPage => {
            let Some(result) = host.result_data() else {
                return;
            };
            if result.rows.is_empty() || result.columns.len() <= 1 {
                return;
            }
            let mut all_null_names = Vec::new();
            for (c, col) in result.columns.iter().enumerate() {
                let is_all_null = result
                    .rows
                    .iter()
                    .all(|row| matches!(row.get(c), None | Some(Value::Null)));
                if is_all_null {
                    all_null_names.push(col.name.clone());
                }
            }
            if all_null_names.is_empty() {
                return;
            }
            let first_name = result.columns.first().map(|c| c.name.clone());
            let col_count = result.columns.len();
            let grid = host.grid_state_mut();
            let mut next_hidden = grid.col_prefs.hidden.clone();
            for name in all_null_names {
                if !next_hidden.iter().any(|h| h == &name) {
                    next_hidden.push(name);
                }
            }
            if next_hidden.len() >= col_count
                && let Some(first) = first_name
            {
                next_hidden.retain(|h| h != &first);
            }
            grid.col_prefs.hidden = next_hidden;
            sync_columns_popover(host, cx);
            cx.notify();
        }
        ColumnsPopoverEvent::ResetLayout => {
            let grid = host.grid_state_mut();
            grid.col_prefs = ColumnLayoutPrefs::default();
            grid.h_scroll.set_offset(point(px(0.), px(0.)));
            sync_columns_popover(host, cx);
            cx.notify();
        }
        ColumnsPopoverEvent::JumpToColumn(col) => jump_to_column(host, *col, window, cx),
    }
}

pub(crate) fn select_cell<V: ResultGridHost>(
    host: &mut V,
    row: usize,
    col: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let grid = host.grid_state_mut();
    grid.selection.select_cell(row, col);
    grid.selected_cell = Some((row, col));
    grid.grid_focus.focus(window, cx);
    grid.inspector_dirty = true;
    if grid.inspector_open {
        sync_inspector_if_needed(host, window, cx);
    }
    cx.notify();
}

fn extend_selection<V: ResultGridHost>(
    host: &mut V,
    row: usize,
    col: usize,
    whole_rows: bool,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let grid = host.grid_state_mut();
    if let (true, Some((r, c))) = (grid.selection.is_empty(), grid.selected_cell) {
        grid.selection.select_cell(r, c);
    }
    if whole_rows && !grid.selection.is_whole_rows() {
        let anchor_row = grid.selection.anchor().map_or(row, |(r, _)| r);
        grid.selection.select_rows(anchor_row, col);
    }
    grid.selection.extend_to(row, col);
    grid.selected_cell = Some((row, col));
    grid.grid_focus.focus(window, cx);
    grid.inspector_dirty = true;
    if grid.inspector_open {
        sync_inspector_if_needed(host, window, cx);
    }
    cx.notify();
}

/// A range drag starting on `(row, col)` anchors there, keeping the selection if it already does.
fn range_drag_started<V: ResultGridHost>(
    host: &mut V,
    row: usize,
    col: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    if host.grid_state().selection.anchor() != Some((row, col)) {
        select_cell(host, row, col, window, cx);
    }
}

/// A range drag over `(row, col)` moves the focus there.
fn range_drag_moved<V: ResultGridHost>(
    host: &mut V,
    row: usize,
    col: usize,
    whole_rows: bool,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    if host.grid_state().selection.focus() != Some((row, col)) {
        extend_selection(host, row, col, whole_rows, window, cx);
    }
}

/// A gutter (whole-row) drag over `row`, keeping the focus column.
fn gutter_row_dragged<V: ResultGridHost>(
    host: &mut V,
    row: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    if row >= result.rows.len() {
        return;
    }
    let col = match host.grid_state().selected_cell {
        Some((_, c)) => c,
        None => {
            let m = grid_metrics(cx);
            let visible_order = host.grid_state().visible_reading_order(result, m);
            visible_order.first().copied().unwrap_or(0)
        }
    };
    range_drag_moved(host, row, col, true, window, cx);
}

pub(crate) fn cell_clicked<V: ResultGridHost>(
    host: &mut V,
    row: usize,
    col: usize,
    click_count: usize,
    modifiers: Modifiers,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    if modifiers.shift {
        extend_selection(host, row, col, false, window, cx);
        return;
    }
    select_cell(host, row, col, window, cx);
    if click_count >= 2 {
        open_inspector_cell(host, row, col, window, cx);
    }
}

pub(crate) fn gutter_row_clicked<V: ResultGridHost>(
    host: &mut V,
    row: usize,
    modifiers: Modifiers,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    if row >= result.rows.len() {
        return;
    }
    let m = grid_metrics(cx);
    let fallback_col = host
        .grid_state()
        .visible_reading_order(result, m)
        .into_iter()
        .next()
        .unwrap_or(0);
    let col = host
        .grid_state()
        .selected_cell
        .map(|(_, c)| c)
        .unwrap_or(fallback_col);
    if modifiers.shift {
        extend_selection(host, row, col, true, window, cx);
        return;
    }
    select_cell(host, row, col, window, cx);
    host.grid_state_mut().selection.select_rows(row, col);
}

pub(crate) fn right_click_cell<V: ResultGridHost>(
    host: &mut V,
    row: usize,
    col: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let m = grid_metrics(cx);
    let visible_order = match host.result_data() {
        Some(result) => host.grid_state().visible_reading_order(result, m),
        None => Vec::new(),
    };
    let grid = host.grid_state_mut();
    grid.context_cell = Some((row, col));
    // Inside a range the range and its active cell stay; the menu targets `context_cell`.
    if grid.selection.contains_cell(row, col, &visible_order) && !grid.selection.is_single_cell() {
        grid.grid_focus.focus(window, cx);
        grid.inspector_dirty = true;
        if grid.inspector_open {
            sync_inspector_if_needed(host, window, cx);
        }
        cx.notify();
    } else {
        select_cell(host, row, col, window, cx);
    }
}

pub(crate) fn ensure_cell_selected<V: ResultGridHost>(
    host: &mut V,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    if host.grid_state().selected_cell.is_some() {
        return;
    }
    let Some(result) = host.result_data() else {
        return;
    };
    if result.columns.is_empty() || result.rows.is_empty() {
        return;
    }
    let m = grid_metrics(cx);
    let first_col = host
        .grid_state()
        .visible_reading_order(result, m)
        .into_iter()
        .next()
        .unwrap_or(0);
    select_cell(host, 0, first_col, window, cx);
}

pub(crate) fn move_selected_cell<V: ResultGridHost>(
    host: &mut V,
    rows: isize,
    cols: isize,
    extend: bool,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data().cloned() else {
        return;
    };
    if result.rows.is_empty() || result.columns.is_empty() {
        return;
    }
    let m = grid_metrics(cx);
    let grid = host.grid_state();
    let resolved = grid.resolve(&result, grid.effective_grid_viewport_px(window), m);
    let visible_order: Vec<usize> = resolved
        .pinned_indices
        .iter()
        .chain(resolved.scroll_indices.iter())
        .copied()
        .collect();
    if visible_order.is_empty() {
        return;
    }
    let Some(selected) = grid.selected_cell else {
        select_cell(host, 0, visible_order[0], window, cx);
        return;
    };
    // Extending moves the range's focus corner, which Ctrl/Cmd+A leaves off the active cell.
    let (cur_row, cur_col) = match grid.selection.focus() {
        Some(focus) if extend => focus,
        _ => selected,
    };
    let next_row = cur_row
        .saturating_add_signed(rows)
        .min(result.rows.len() - 1);
    let col_pos = visible_order.iter().position(|&c| c == cur_col).unwrap_or(0);
    let next_pos = col_pos
        .saturating_add_signed(cols)
        .min(visible_order.len() - 1);
    let next_col = visible_order[next_pos];
    if extend {
        extend_selection(host, next_row, next_col, false, window, cx);
    } else {
        select_cell(host, next_row, next_col, window, cx);
    }
    let grid = host.grid_state_mut();
    grid.wheel.cancel();
    grid.list_scroll
        .scroll_to_item(next_row, ScrollStrategy::Nearest);
    grid.pinned_list_scroll
        .scroll_to_item(next_row, ScrollStrategy::Nearest);
    let offset = grid.h_scroll.offset();
    let viewport = grid.effective_scroll_viewport_px(&result, &resolved, window, m);
    let scrolled = -f32::from(offset.x);
    if let Some(target) = scroll_x_to_reveal_resolved(&resolved, next_col, scrolled, viewport)
        && target != scrolled
    {
        grid.h_scroll.set_offset(point(px(-target), offset.y));
    }
}

pub(crate) fn select_all_cells<V: ResultGridHost>(
    host: &mut V,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    let count = result.rows.len();
    if count == 0 || result.columns.is_empty() {
        return;
    }
    let m = grid_metrics(cx);
    let first_col = host
        .grid_state()
        .visible_reading_order(result, m)
        .first()
        .copied();
    let grid = host.grid_state_mut();
    let Some(focus_col) = grid.selected_cell.map(|(_, c)| c).or(first_col) else {
        return;
    };
    grid.selection.select_all(count, focus_col);
    // Like Excel, the active cell stays put; without one it is the top-left cell.
    if grid.selected_cell.is_none() {
        grid.selected_cell = Some((0, focus_col));
    }
    grid.grid_focus.focus(window, cx);
    grid.inspector_dirty = true;
    if grid.inspector_open {
        sync_inspector_if_needed(host, window, cx);
    }
    cx.notify();
}

pub(crate) fn build_inspector_snapshot<V: ResultGridHost>(host: &V) -> Option<InspectorSnapshot> {
    let result = host.result_data()?;
    if result.columns.is_empty() || result.rows.is_empty() {
        return None;
    }
    let (row_idx, active_col) = match host.grid_state().selected_cell {
        Some((r, c)) => (r, c),
        None => (0, 0),
    };
    let row = result.rows.get(row_idx)?;
    let active_col = active_col.min(result.columns.len().saturating_sub(1));
    let fields = result
        .columns
        .iter()
        .enumerate()
        .map(|(c, col)| {
            let val = row.get(c).cloned().unwrap_or(Value::Null);
            (col.clone(), FieldState::Value(val), false)
        })
        .collect();
    Some(InspectorSnapshot {
        target: InspectorTarget::ReadOnly(row_idx),
        row_label: trf!("Row {n}", n = row_idx + 1),
        active_col,
        engine: host.engine(),
        access: host.access(),
        database: host.database().to_string(),
        schema: host.row_schema(result),
        fields,
        locked_key_columns: Vec::new(),
        edit_blocked: Some(tr("Read-only result")),
        insert_blocked: Some(tr("Read-only result")),
        committing: false,
        deleted: false,
        peek_states: HashMap::new(),
        referencing: ReferencingSnapshot::Ready(Vec::new()),
    })
}

pub(crate) fn sync_inspector_if_needed<V: ResultGridHost>(
    host: &mut V,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    if !host.grid_state().inspector_dirty {
        return;
    }
    host.grid_state_mut().inspector_dirty = false;
    let snapshot = build_inspector_snapshot(host);
    host.grid_state()
        .inspector
        .update(cx, |insp, cx| insp.set_snapshot(snapshot, window, cx));
}

pub(crate) fn toggle_inspector_from_ui<V: ResultGridHost>(
    host: &mut V,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    if host.grid_state().inspector_open {
        let focus = host.grid_state().grid_focus.clone();
        focus.focus(window, cx);
    } else {
        ensure_cell_selected(host, window, cx);
        host.grid_state_mut().inspector_dirty = true;
        sync_inspector_if_needed(host, window, cx);
    }
    host.on_inspector_toggle(RequestInspectorToggle::Toggle, cx);
    cx.notify();
}

pub(crate) fn open_inspector_cell<V: ResultGridHost>(
    host: &mut V,
    row: usize,
    col: usize,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    select_cell(host, row, col, window, cx);
    host.grid_state().inspector.update(cx, |insp, cx| {
        insp.set_tab(InspectorTab::Cell, window, cx);
    });
    host.grid_state_mut().inspector_dirty = true;
    sync_inspector_if_needed(host, window, cx);
    host.on_inspector_toggle(RequestInspectorToggle::Open, cx);
    cx.notify();
}

fn handle_inspector_event<V: ResultGridHost>(
    host: &mut V,
    event: &CellInspectorEvent,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let target_row = host
        .grid_state()
        .inspector
        .read(cx)
        .target()
        .map(|t| match t {
            InspectorTarget::Loaded(r) | InspectorTarget::ReadOnly(r) => r,
            InspectorTarget::Draft(_) => 0,
        })
        .or_else(|| host.grid_state().selected_cell.map(|(r, _)| r));

    match event {
        CellInspectorEvent::Close => {
            host.grid_state().grid_focus.focus(window, cx);
            host.on_inspector_toggle(RequestInspectorToggle::Close, cx);
            cx.notify();
        }
        CellInspectorEvent::SwitchTab(_) => {
            cx.notify();
        }
        CellInspectorEvent::FocusColumn(col) => {
            if let Some(r) = target_row {
                reveal_and_unhide_column(host, *col, window, cx);
                select_cell(host, r, *col, window, cx);
                host.grid_state()
                    .inspector
                    .update(cx, |insp, cx| insp.focus(window, cx));
            }
        }
        CellInspectorEvent::CopyRow(fmt) => {
            if let Some(r) = target_row {
                let col = host.grid_state().selected_cell.map(|(_, c)| c);
                copy_result_row(host, r, *fmt, col, cx);
            }
        }
        CellInspectorEvent::FollowFk(fk_target) => {
            host.open_jump(fk_target.clone(), cx);
        }
        CellInspectorEvent::StageValue { .. }
        | CellInspectorEvent::ClearDraftField { .. }
        | CellInspectorEvent::RevertCell { .. }
        | CellInspectorEvent::DuplicateRow
        | CellInspectorEvent::ToggleDeleteRow
        | CellInspectorEvent::RemoveDraft
        | CellInspectorEvent::PeekFk { .. }
        | CellInspectorEvent::CommitStaged => {}
    }
}

pub(crate) fn copy_result_cell<V: ResultGridHost>(
    host: &mut V,
    r: usize,
    c: usize,
    cx: &mut Context<V>,
) {
    let Some(val) = host
        .result_data()
        .and_then(|res| res.rows.get(r))
        .and_then(|row| row.get(c))
    else {
        return;
    };
    cx.write_to_clipboard(ClipboardItem::new_string(format_cell(val)));
    host.on_grid_status("Copied".into(), cx);
}

pub(crate) fn copy_selected_payload(
    result: &QueryResult,
    engine: EngineKind,
    selection: &GridSelection,
    selected_cell: Option<(usize, usize)>,
    visible_order: &[usize],
) -> Option<String> {
    if !selection.is_empty() && !selection.is_single_cell() {
        return range_payload(
            result,
            engine,
            selection,
            visible_order,
            CopyFormat::Tsv,
            selected_cell.map(|(_, c)| c),
        );
    }
    let (r, c) = selected_cell?;
    let val = result.rows.get(r)?.get(c)?;
    Some(format_cell(val))
}

fn range_payload(
    result: &QueryResult,
    engine: EngineKind,
    selection: &GridSelection,
    visible_order: &[usize],
    format: CopyFormat,
    focused_col: Option<usize>,
) -> Option<String> {
    let row_slices: Vec<&[Value]> = selection
        .rows()
        .into_iter()
        .filter_map(|r| result.rows.get(r).map(Vec::as_slice))
        .collect();
    if row_slices.is_empty() {
        return None;
    }
    let table = single_origin_table(&result.columns).unwrap_or("results");
    let focused = focused_col.filter(|&c| c < result.columns.len());
    Some(format_selection(
        format,
        engine,
        table,
        &result.columns,
        &row_slices,
        &selection.columns(visible_order),
        focused,
    ))
}

/// Copies the rectangular selection in `format` (see [`format_selection`] for scoping).
pub(crate) fn copy_result_range<V: ResultGridHost>(
    host: &mut V,
    format: CopyFormat,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    let visible_order = host.grid_state().visible_reading_order(result, grid_metrics(cx));
    let Some(text) = range_payload(
        result,
        host.engine(),
        &host.grid_state().selection,
        &visible_order,
        format,
        host.grid_state().selected_cell.map(|(_, c)| c),
    ) else {
        return;
    };
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    host.on_grid_status("Copied".into(), cx);
}

pub(crate) fn copy_selected_cell<V: ResultGridHost>(host: &mut V, cx: &mut Context<V>) {
    let Some(result) = host.result_data() else {
        return;
    };
    let visible_order = host.grid_state().visible_reading_order(result, grid_metrics(cx));
    let Some(text) = copy_selected_payload(
        result,
        host.engine(),
        &host.grid_state().selection,
        host.grid_state().selected_cell,
        &visible_order,
    ) else {
        return;
    };
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    host.on_grid_status("Copied".into(), cx);
}

pub(crate) fn copy_result_rows<V: ResultGridHost>(
    host: &mut V,
    rows: &[usize],
    format: CopyFormat,
    focused_col: Option<usize>,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    let row_slices: Vec<&[Value]> = rows
        .iter()
        .filter_map(|&r| result.rows.get(r).map(Vec::as_slice))
        .collect();
    if row_slices.is_empty() {
        return;
    }
    let table = single_origin_table(&result.columns).unwrap_or("results");
    let col_idx = focused_col
        .or_else(|| host.grid_state().selected_cell.map(|(_, c)| c))
        .filter(|&c| c < result.columns.len());
    let text = format_rows_with_col(
        format,
        host.engine(),
        table,
        &result.columns,
        &row_slices,
        col_idx,
    );
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    host.on_grid_status("Copied".into(), cx);
}

pub(crate) fn copy_result_row<V: ResultGridHost>(
    host: &mut V,
    r: usize,
    format: CopyFormat,
    focused_col: Option<usize>,
    cx: &mut Context<V>,
) {
    copy_result_rows(host, &[r], format, focused_col, cx);
}

pub(crate) fn copy_result_column_in_list<V: ResultGridHost>(
    host: &mut V,
    c: usize,
    cx: &mut Context<V>,
) {
    let Some(result) = host.result_data() else {
        return;
    };
    let values: Vec<&Value> = result.rows.iter().filter_map(|row| row.get(c)).collect();
    if values.is_empty() {
        return;
    }
    let text = format_in_list(host.engine(), &values);
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    host.on_grid_status("Copied".into(), cx);
}

pub(crate) fn render_columns_popover_button<V: ResultGridHost>(
    host: &V,
    id_prefix: &'static str,
    fallback_viewport_px: f32,
    cx: &mut Context<V>,
) -> Popover {
    let grid = host.grid_state();
    let (total_cols, hidden_cols, pinned_cols) = match host.result_data() {
        Some(result) if !result.columns.is_empty() => {
            let m = grid_metrics(cx);
            let resolved = grid.resolve(result, grid.measured_grid_viewport_px_or(fallback_viewport_px), m);
            (
                result.columns.len(),
                resolved.hidden_count,
                resolved.pinned_indices.len(),
            )
        }
        _ => (0, 0, 0),
    };
    let shown_cols = total_cols.saturating_sub(hidden_cols);
    let cols_customized =
        hidden_cols > 0 || pinned_cols > 0 || !grid.col_prefs.order.is_empty();
    let cols_tip = if hidden_cols > 0 {
        trf!(
            "Columns {shown}/{total}: show, hide, pin, or jump to columns",
            shown = shown_cols,
            total = total_cols
        )
    } else {
        tr("Columns: show, hide, pin, or jump to columns").to_string()
    };
    let weak = cx.entity().downgrade();
    let cols_btn = icon_button(
        SharedString::from(format!("{id_prefix}-columns-btn")),
        IconName::Columns3,
        tr("Columns"),
    )
    .flex_none()
    .disabled(total_cols == 0)
    .selected(cols_customized)
    .tooltip(cols_tip);
    Popover::new(format!("{id_prefix}-columns-popover"))
        .anchor(Anchor::TopLeft)
        .open(grid.columns_popover_open)
        .on_open_change(move |is_open, window, cx| {
            weak.update(cx, |this, cx| {
                if *is_open {
                    sync_columns_popover(this, cx);
                    this.grid_state().columns_popover.update(cx, |pop, cx| {
                        pop.clear_search(window, cx);
                    });
                    this.grid_state_mut().columns_popover_open = true;
                    cx.on_next_frame(window, |this, window, cx| {
                        if this.grid_state().columns_popover_open {
                            this.grid_state().columns_popover.update(cx, |pop, cx| {
                                pop.focus_handle(cx).focus(window, cx);
                            });
                        }
                    });
                    cx.notify();
                } else if this.grid_state().columns_popover_open {
                    this.grid_state_mut().columns_popover_open = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .trigger(cols_btn)
        .map(|pop| popover_frame(pop, cx))
        .when(grid.columns_popover_open, |pop| {
            pop.child(grid.columns_popover.clone())
        })
}

fn build_header_menu<V: ResultGridHost>(
    view: &Entity<V>,
    col_idx: usize,
    mut menu: Menu,
    _window: &mut Window,
    cx: &mut Context<Menu>,
) -> Menu {
    let host = view.read(cx);
    let Some(result) = host.result_data() else {
        return menu;
    };
    let Some(col) = result.columns.get(col_idx) else {
        return menu;
    };
    let col_name = col.name.clone();
    let grid = host.grid_state();
    let is_pinned = grid.col_prefs.pinned.iter().any(|p| p == &col_name);
    let has_custom_width = grid.col_prefs.widths.contains_key(&col_name);
    let resolved = grid.resolve_fallback(result, grid_metrics(cx));
    let visible_count = resolved.pinned_indices.len() + resolved.scroll_indices.len();
    let weak = view.downgrade();

    let w_pin = weak.clone();
    let n_pin = col_name.clone();
    menu = menu.item(
        MenuItem::new(if is_pinned { tr("Unpin") } else { tr("Pin Left") })
            .icon(if is_pinned {
                IconName::PinOff
            } else {
                IconName::Pin
            })
            .on_click(move |_, _, cx| {
                w_pin
                    .update(cx, |this, cx| toggle_column_pin(this, &n_pin, cx))
                    .ok();
            }),
    );

    let w_hide = weak.clone();
    let n_hide = col_name.clone();
    menu = menu.item(
        MenuItem::new(tr("Hide Column"))
            .disabled(visible_count <= 1)
            .on_click(move |_, _, cx| {
                w_hide
                    .update(cx, |this, cx| hide_column(this, &n_hide, cx))
                    .ok();
            }),
    );

    let w_reset_w = weak.clone();
    let n_reset_w = col_name.clone();
    menu = menu.item(
        MenuItem::new(tr("Reset Column Width"))
            .disabled(!has_custom_width)
            .on_click(move |_, _, cx| {
                w_reset_w
                    .update(cx, |this, cx| reset_column_width(this, &n_reset_w, cx))
                    .ok();
            }),
    );

    menu = menu.separator();
    let w_copy = weak;
    let n_copy = col_name;
    menu.item(
        MenuItem::new(tr("Copy Column Name"))
            .icon(IconName::Copy)
            .on_click(move |_, _, cx| {
                w_copy
                    .update(cx, |this, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(n_copy.clone()));
                        this.on_grid_status("Copied".into(), cx);
                    })
                    .ok();
            }),
    )
}

fn build_cell_context_menu<V: ResultGridHost>(
    view: &Entity<V>,
    r: usize,
    c: usize,
    mut menu: Menu,
    window: &mut Window,
    cx: &mut Context<Menu>,
) -> Menu {
    let weak = view.downgrade();
    let fk_target = view.read(cx).cell_fk_target(r, c);
    if let Some(ref t) = fk_target {
        let pt = t.clone();
        let ot = t.clone();
        let w_preview = weak.clone();
        let w_open = weak.clone();
        menu = menu
            .item(
                MenuItem::new(trf!("Preview {table} row", table = pt.table)).on_click(
                    move |_, _, cx| {
                        w_preview
                            .update(cx, |this, cx| {
                                this.open_fk_popover(r, c, pt.clone(), cx);
                            })
                            .ok();
                    },
                ),
            )
            .item(
                MenuItem::new(trf!("Open {table} in new tab", table = ot.table)).on_click(
                    move |_, _, cx| {
                        w_open
                            .update(cx, |this, cx| {
                                this.open_jump(ot.clone(), cx);
                            })
                            .ok();
                    },
                ),
            )
            .separator();
    }

    let w_insp = weak.clone();
    menu = menu
        .item(
            MenuItem::new(tr("Inspect Cell")).on_click(move |_, window, cx| {
                w_insp
                    .update(cx, |this, cx| open_inspector_cell(this, r, c, window, cx))
                    .ok();
            }),
        )
        .separator();

    let target_rows: Vec<usize> = {
        let grid = view.read(cx).grid_state();
        if grid.selection.is_whole_rows()
            && grid.selection.contains(r)
            && grid.selection.len() > 1
        {
            grid.selection.rows()
        } else {
            vec![r]
        }
    };
    let range_mode = !view.read(cx).grid_state().selection.is_single_cell()
        && view.read(cx).grid_state().selection.contains(r);
    let copy_rows_label = if range_mode {
        tr("Copy selection as").to_string()
    } else if target_rows.len() >= 2 {
        trf!("Copy {n} rows", n = target_rows.len())
    } else {
        tr("Copy row").to_string()
    };

    let w_cell = weak.clone();
    let w_row = weak.clone();
    let w_col_in = weak;
    menu.item(MenuItem::new(tr("Copy cell")).on_click(move |_, _, cx| {
        w_cell
            .update(cx, |this, cx| copy_result_cell(this, r, c, cx))
            .ok();
    }))
    .submenu(copy_rows_label, window, cx, move |sub, _, _| {
        [
            ("TSV", CopyFormat::Tsv),
            ("CSV", CopyFormat::Csv),
            ("JSON", CopyFormat::Json),
            ("Markdown", CopyFormat::Markdown),
            ("XML", CopyFormat::Xml),
            ("SQL INSERT", CopyFormat::SqlInsert),
            ("SQL UPDATE", CopyFormat::SqlUpdate),
        ]
        .into_iter()
        .fold(sub, |sub, (label, fmt)| {
            let w = w_row.clone();
            let rows_vec = target_rows.clone();
            sub.item(MenuItem::new(label).on_click(move |_, _, cx| {
                w.update(cx, |this, cx| {
                    if range_mode {
                        copy_result_range(this, fmt, cx)
                    } else {
                        copy_result_rows(this, &rows_vec, fmt, Some(c), cx)
                    }
                })
                .ok();
            }))
        })
    })
    .item(
        MenuItem::new(tr("Copy column as IN (…)"))
            .on_click(move |_, _, cx| {
                w_col_in
                    .update(cx, |this, cx| copy_result_column_in_list(this, c, cx))
                    .ok();
            }),
    )
}

fn dismiss_empty_menu<V: ResultGridHost>(
    view: &Entity<V>,
    menu: Menu,
    window: &mut Window,
    cx: &mut Context<Menu>,
) -> Menu {
    let grid_focus = view.read(cx).grid_state().grid_focus.clone();
    cx.defer_in(window, move |_, window, cx| {
        cx.emit(DismissEvent);
        grid_focus.focus(window, cx);
    });
    menu
}

fn render_rows_for_zone<V: ResultGridHost>(
    host: &V,
    range: Range<usize>,
    pinned_zone: bool,
    resolved: &ResolvedColumns,
    m: GridMetrics,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let p = palette(cx);
    let Some(result) = host.result_data() else {
        return Vec::new();
    };
    let grid = host.grid_state();
    let span = if pinned_zone {
        None
    } else {
        let scroll_widths: Vec<Pixels> = resolved
            .scroll_indices
            .iter()
            .map(|&c| px(resolved.effective_widths[c]))
            .collect();
        Some(data_grid::columns_in_view(
            &scroll_widths,
            &grid.h_scroll,
            window,
        ))
    };
    let visible_cols: &[usize] = match &span {
        None => &resolved.pinned_indices,
        Some(span) => &resolved.scroll_indices[span.range.clone()],
    };
    let columns = &result.columns;
    let col_count = columns.len();
    let visible_tones = grid.visible_tones.clone();
    if !pinned_zone {
        visible_tones.borrow_mut().clear();
    }
    // Columns tinted as in-range; none for a single cell (it only gets the border) or whole
    // rows (their row tone already marks them).
    let range_cols = if grid.selection.is_single_cell() || grid.selection.is_whole_rows() {
        Vec::new()
    } else {
        let visible_order: Vec<usize> = resolved
            .pinned_indices
            .iter()
            .chain(&resolved.scroll_indices)
            .copied()
            .collect();
        grid.selection.columns(&visible_order)
    };
    let view_id = cx.entity_id();
    range
        .filter_map(|r| {
            let row = result.rows.get(r)?;
            let selected_row = grid.selection.is_whole_rows() && grid.selection.contains(r);
            let tone = if selected_row {
                data_grid::RowTone::Selected
            } else {
                data_grid::RowTone::Normal
            };
            if !pinned_zone {
                visible_tones.borrow_mut().insert(r, tone);
            }
            let cells = visible_cols.iter().copied().map(|c| {
                let column = &columns[c];
                let value = row.get(c).unwrap_or(&Value::Null);
                let kind = classify_column(column, value);
                let cell_id = r * col_count + c;
                let is_selected_cell = grid.selected_cell == Some((r, c));
                let fk_target = host.cell_fk_target(r, c);
                let has_fk = fk_target.is_some();
                let show_expand =
                    matches!(kind, RichKind::Json | RichKind::Array | RichKind::Binary);
                let right_pad = match (has_fk, show_expand && is_selected_cell) {
                    (true, true) => Some(px(38.)),
                    (true, false) => Some(px(22.)),
                    (false, true) => Some(px(22.)),
                    (false, false) => None,
                };
                let cell = data_grid::body_cell_with_metrics(
                    &p,
                    cell_id,
                    px(resolved.effective_widths[c]),
                    value,
                    BodyCellOptions {
                        staged: false,
                        selected_cell: is_selected_cell,
                        highlight_bg: grid
                            .find
                            .as_ref()
                            .is_some_and(|f| f.match_set.contains(&(r, c)))
                            .then(|| highlight_tint(&p, HighlightColor::Amber)),
                        cell_px: m.cell_px,
                        in_range: grid.selection.contains(r) && range_cols.contains(&c),
                    },
                )
                .when_some(right_pad, |d, pr| d.pr(pr))
                .on_drag(
                    data_grid::DraggedCellRange {
                        view: view_id,
                        whole_rows: false,
                    },
                    {
                        let view = cx.entity().downgrade();
                        move |dragged, _, window, cx| {
                            view.update(cx, |this, cx| range_drag_started(this, r, c, window, cx))
                                .ok();
                            cx.new(|_| dragged.clone())
                        }
                    },
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    cell_clicked(
                        this,
                        r,
                        c,
                        event.click_count(),
                        event.modifiers(),
                        window,
                        cx,
                    );
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, window, cx| {
                        right_click_cell(this, r, c, window, cx);
                    }),
                )
                .child(data_grid::rich_cell_value(&p, kind, value, false))
                .when(show_expand, |d| {
                    d.child(
                        data_grid::cell_trigger_button(
                            &p,
                            cell_id,
                            IconName::Maximize2,
                            tr("Inspect cell  Space"),
                            is_selected_cell,
                            has_fk,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            open_inspector_cell(this, r, c, window, cx);
                        })),
                    )
                })
                .when_some(fk_target, |d, target| {
                    let tip = target.tooltip();
                    d.child(data_grid::fk_arrow(&p, cell_id, tip).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.open_jump(target.clone(), cx);
                        },
                    )))
                });
                let cell_el = cell.into_any_element();
                host.render_cell_popover(r, c, cell_el, cell_id, cx)
            });
            let row_el = data_grid::body_row_with_metrics(&p, r, tone, m);
            Some(match &span {
                None => row_el.children(cells).into_any_element(),
                Some(span) => data_grid::spanned_row(row_el, span, cells).into_any_element(),
            })
        })
        .collect()
}

pub(crate) fn render_grid_frame<V: ResultGridHost>(
    host: &V,
    id_prefix: &'static str,
    window: &Window,
    cx: &mut Context<V>,
) -> AnyElement {
    let p = palette(cx);
    let Some(result) = host.result_data() else {
        return div().into_any_element();
    };
    if result.columns.is_empty() {
        return empty_state(&p, tr("No columns")).into_any_element();
    }
    let m = grid_metrics(cx);
    let grid = host.grid_state();
    let viewport_px = grid.effective_grid_viewport_px(window);
    let resolved = Rc::new(grid.resolve(result, viewport_px, m));

    let col_names: Rc<Vec<String>> =
        Rc::new(result.columns.iter().map(|c| c.name.clone()).collect());
    let weak_resize = cx.entity().downgrade();
    let col_names_resize = col_names.clone();
    let on_resize: data_grid::HeaderResizeFn =
        Rc::new(move |col_idx, width_px, finished, _, cx| {
            let Some(col_name) = col_names_resize.get(col_idx).cloned() else {
                return;
            };
            weak_resize
                .update(cx, |this, cx| {
                    this.grid_state_mut()
                        .col_prefs
                        .widths
                        .insert(col_name, width_px);
                    if finished {
                        sync_columns_popover(this, cx);
                    }
                    cx.notify();
                })
                .ok();
        });

    let weak_fit = cx.entity().downgrade();
    let col_names_fit = col_names.clone();
    let on_auto_fit: data_grid::HeaderAutoFitFn = Rc::new(move |col_idx, _, cx| {
        let Some(col_name) = col_names_fit.get(col_idx).cloned() else {
            return;
        };
        weak_fit
            .update(cx, |this, cx| {
                let m = grid_metrics(cx);
                if let Some(res) = this.result_data() {
                    let w = auto_fit_column_width_with_metrics(res, col_idx, m);
                    this.grid_state_mut().col_prefs.widths.insert(col_name, w);
                    sync_columns_popover(this, cx);
                    cx.notify();
                }
            })
            .ok();
    });

    let weak_header_menu = cx.entity().downgrade();
    let on_header_menu: data_grid::HeaderMenuFn = Rc::new(move |col_idx, menu, window, cx| {
        let Some(view) = weak_header_menu.upgrade() else {
            return menu;
        };
        build_header_menu(&view, col_idx, menu, window, cx)
    });

    let weak_reorder = cx.entity().downgrade();
    let col_names_reorder = col_names;
    let on_reorder: data_grid::HeaderReorderFn =
        Rc::new(move |dragged_col, target_col, insert_after, target_in_pinned, _, cx| {
            let Some(dragged_name) = col_names_reorder.get(dragged_col).cloned() else {
                return;
            };
            let Some(target_name) = col_names_reorder.get(target_col).cloned() else {
                return;
            };
            weak_reorder
                .update(cx, |this, cx| {
                    reorder_columns(
                        this,
                        &dragged_name,
                        &target_name,
                        insert_after,
                        target_in_pinned,
                        cx,
                    );
                })
                .ok();
        });

    let callbacks = HeaderResizeCallbacks {
        on_resize,
        on_auto_fit,
        on_header_menu: Some(on_header_menu),
        on_reorder: Some(on_reorder),
        on_click: None,
    };

    let make_header_cell = |c: usize, in_pinned: bool| {
        let column = &result.columns[c];
        data_grid::header_cell_interactive(
            &p,
            m,
            c,
            px(resolved.effective_widths[c]),
            column,
            None,
            in_pinned,
            &callbacks,
        )
    };

    let scroll_header = data_grid::header_row_with_metrics(
        &p,
        m,
        resolved
            .scroll_indices
            .iter()
            .copied()
            .map(|c| make_header_cell(c, false)),
    );
    let total_rows = result.rows.len();
    let row_tones = grid.visible_tones.clone();
    let gutter_view = cx.entity().downgrade();
    let gutter_drag_view = cx.entity().downgrade();
    let gutter = data_grid::RowNumberGutter {
        start_number: 1,
        row_count: total_rows,
        draft_count: 0,
        row_tone: Some(Box::new(move |i| {
            row_tones
                .borrow()
                .get(&i)
                .copied()
                .unwrap_or(data_grid::RowTone::Normal)
        })),
        on_click: Some(Box::new(move |display_index, modifiers, window, cx| {
            gutter_view
                .update(cx, |this, cx| {
                    gutter_row_clicked(this, display_index, modifiers, window, cx);
                })
                .ok();
        })),
        on_drag: Some(Box::new(move |display_index, window, cx| {
            gutter_drag_view
                .update(cx, |this, cx| {
                    gutter_row_dragged(this, display_index, window, cx);
                })
                .ok();
        })),
    };
    let resolved_scroll = resolved.clone();
    let scroll_rows = uniform_list(
        format!("{id_prefix}-rows"),
        total_rows,
        cx.processor(move |this, range: Range<usize>, window, cx| {
            render_rows_for_zone(this, range, false, &resolved_scroll, m, window, cx)
        }),
    );
    let pinned = (!resolved.pinned_indices.is_empty()).then(|| {
        let pinned_header = data_grid::header_row_with_metrics(
            &p,
            m,
            resolved
                .pinned_indices
                .iter()
                .copied()
                .map(|c| make_header_cell(c, true)),
        );
        let resolved_pinned = resolved.clone();
        let pinned_rows = uniform_list(
            format!("{id_prefix}-pinned-rows"),
            total_rows,
            cx.processor(move |this, range: Range<usize>, window, cx| {
                render_rows_for_zone(this, range, true, &resolved_pinned, m, window, cx)
            }),
        );
        PinnedGridZone {
            header: pinned_header,
            rows: pinned_rows,
            list_scroll: &grid.pinned_list_scroll,
            width: px(resolved.pinned_total_px),
        }
    });

    let menu_view = cx.entity().downgrade();
    let body_menu: data_grid::BodyMenu = Rc::new(move |menu, window, cx| {
        let Some(view) = menu_view.upgrade() else {
            return menu;
        };
        let context_cell = view.read(cx).grid_state().context_cell;
        match context_cell {
            Some((r, c)) => build_cell_context_menu(&view, r, c, menu, window, cx),
            None => dismiss_empty_menu(&view, menu, window, cx),
        }
    });

    let grid_probe =
        data_grid::width_probe(grid.grid_viewport_width.clone(), cx.entity().downgrade());
    let zone_cols = |indices: &[usize]| -> Vec<(usize, f32)> {
        indices
            .iter()
            .map(|&c| (c, resolved.effective_widths[c]))
            .collect()
    };
    let cell_drag_view = cx.entity().downgrade();
    let frame = data_grid::frame_resolved(
        cx,
        scroll_header,
        scroll_rows,
        pinned,
        GridFrameState {
            metrics: m,
            scroll_total_width: px(resolved.scroll_total_px),
            list_scroll: &grid.list_scroll,
            h_scroll: &grid.h_scroll,
            wheel: &grid.wheel,
            gutter,
            body_menu: Some(body_menu),
            range_drag: Some(data_grid::RangeDrag {
                view: cx.entity_id(),
                pinned_cols: zone_cols(&resolved.pinned_indices),
                scroll_cols: zone_cols(&resolved.scroll_indices),
                on_cell: Box::new(move |row, col, window, cx| {
                    cell_drag_view
                        .update(cx, |this, cx| {
                            range_drag_moved(this, row, col, false, window, cx)
                        })
                        .ok();
                }),
            }),
        },
    )
    .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, _| {
        if event.button == MouseButton::Right {
            this.grid_state_mut().context_cell = None;
        }
    }))
    .key_context(QUERY_RESULT_GRID)
    .track_focus(&grid.grid_focus)
    .on_mouse_down(
        MouseButton::Left,
        focus_on_press(grid.grid_focus.clone()),
    )
    .on_action(cx.listener(|this, _: &PeekReference, _, cx| this.peek_selected(cx)))
    .on_action(cx.listener(|this, _: &ToggleInspector, window, cx| {
        toggle_inspector_from_ui(this, window, cx);
    }))
    .on_action(cx.listener(|this, _: &CopyGridCell, _, cx| copy_selected_cell(this, cx)))
    .on_action(cx.listener(|this, _: &FindInGrid, window, cx| open_find(this, window, cx)))
    .on_action(cx.listener(|this, _: &SelectCellUp, window, cx| {
        move_selected_cell(this, -1, 0, false, window, cx);
    }))
    .on_action(cx.listener(|this, _: &SelectCellDown, window, cx| {
        move_selected_cell(this, 1, 0, false, window, cx);
    }))
    .on_action(cx.listener(|this, _: &SelectCellLeft, window, cx| {
        move_selected_cell(this, 0, -1, false, window, cx);
    }))
    .on_action(cx.listener(|this, _: &SelectCellRight, window, cx| {
        move_selected_cell(this, 0, 1, false, window, cx);
    }))
    .on_action(cx.listener(|this, _: &ExtendSelectionUp, window, cx| {
        move_selected_cell(this, -1, 0, true, window, cx);
    }))
    .on_action(cx.listener(|this, _: &ExtendSelectionDown, window, cx| {
        move_selected_cell(this, 1, 0, true, window, cx);
    }))
    .on_action(cx.listener(|this, _: &ExtendSelectionLeft, window, cx| {
        move_selected_cell(this, 0, -1, true, window, cx);
    }))
    .on_action(cx.listener(|this, _: &ExtendSelectionRight, window, cx| {
        move_selected_cell(this, 0, 1, true, window, cx);
    }))
    .on_action(cx.listener(|this, _: &SelectAllGridCells, window, cx| {
        select_all_cells(this, window, cx);
    }))
    .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
        if !this.on_grid_escape(window, cx) {
            cx.propagate();
        }
    }));

    let find_bar = render_find_bar(host, cx);
    let find_open = find_bar.is_some();
    div()
        .size_full()
        .flex()
        .flex_col()
        .when(find_open, |d| {
            d.on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                close_find(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| close_find(this, window, cx)))
        })
        .children(find_bar)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .relative()
                .child(grid_probe)
                .child(frame),
        )
        .into_any_element()
}

/// Returns the shared origin table name when every column in `columns` comes from one table
/// (matching both database and table name so cross-database joins of identically named tables
/// do not falsely collide).
pub(crate) fn single_origin_table(columns: &[ColumnInfo]) -> Option<&str> {
    let first = columns.first()?.origin.as_ref()?;
    columns
        .iter()
        .all(|c| {
            c.origin
                .as_ref()
                .is_some_and(|o| o.database == first.database && o.table == first.table)
        })
        .then_some(first.table.as_str())
}

struct CompactGrid {
    result: QueryResult,
    widths_cache: RefCell<(GridMetrics, Vec<Pixels>)>,
    list_scroll: UniformListScrollHandle,
    wheel: WheelGlide,
    h_scroll: ScrollHandle,
}

impl CompactGrid {
    fn widths_for(&self, m: GridMetrics) -> Vec<Pixels> {
        let mut cache = self.widths_cache.borrow_mut();
        if cache.0 != m {
            cache.1 = column_widths_with_metrics(&self.result, m);
            cache.0 = m;
        }
        cache.1.clone()
    }
}

#[derive(Clone)]
struct ResultExportContext {
    connection_id: String,
    connection_name: String,
    database: String,
    engine: EngineKind,
    access: AccessMode,
    manager: Arc<ConnectionManager>,
    runtime: Handle,
}

struct TabGrid {
    result: QueryResult,
    grid: ResultGridState,
    toolbar_width: Rc<Cell<Pixels>>,
    export: ExportController<ResultGrid>,
    export_ctx: Option<ResultExportContext>,
    status: Option<String>,
    status_seq: u64,
}

enum ResultGridInner {
    Compact(CompactGrid),
    Tab(Box<TabGrid>),
}

/// Virtualized read-only grid for [`QueryResult`], supporting compact preview and full tab modes.
pub struct ResultGrid {
    inner: ResultGridInner,
}

impl EventEmitter<RequestInspectorToggle> for ResultGrid {}
impl EventEmitter<RequestCompactDensity> for ResultGrid {}
impl EventEmitter<HoistedModalChanged> for ResultGrid {}

impl ResultGrid {
    /// Creates a bare grid with zero toolbar/footer chrome for [`ApprovalCard`] `--preview` tables.
    pub fn new_compact(result: QueryResult) -> Self {
        let default_m = GridDensity::Standard.metrics(DEFAULT_MONO_FONT_SIZE, 1.0);
        let widths = column_widths_with_metrics(&result, default_m);
        Self {
            inner: ResultGridInner::Compact(CompactGrid {
                widths_cache: RefCell::new((default_m, widths)),
                result,
                list_scroll: UniformListScrollHandle::new(),
                wheel: WheelGlide::default(),
                h_scroll: ScrollHandle::new(),
            }),
        }
    }

    /// Creates a full Result tab grid with `ViewToolbar`, wide-column controls, `StatusFooter`,
    /// `Export`, and read-only `CellInspector` routed to `RightDock`.
    pub fn new_tab(result: QueryResult, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let grid = ResultGridState::new(Some(&result), window, cx);
        let export = ExportController::new(
            |view: &mut Self| match &mut view.inner {
                ResultGridInner::Tab(tab) => &mut tab.export,
                ResultGridInner::Compact(_) => {
                    unreachable!("ExportController is only used in ResultGridMode::Tab")
                }
            },
            Self::export_source,
        );
        Self {
            inner: ResultGridInner::Tab(Box::new(TabGrid {
                result,
                grid,
                toolbar_width: Rc::new(Cell::new(px(0.))),
                export,
                export_ctx: None,
                status: None,
                status_seq: 0,
            })),
        }
    }

    /// Returns this grid's display mode.
    pub fn mode(&self) -> ResultGridMode {
        match &self.inner {
            ResultGridInner::Compact(_) => ResultGridMode::Compact,
            ResultGridInner::Tab(_) => ResultGridMode::Tab,
        }
    }

    /// Supplies connection/services context for `Export` in standalone `TabKind::Result` tabs.
    pub fn set_export_context(
        &mut self,
        key: WorktreeKey,
        connection: Option<&ConnectionConfig>,
        services: &Services,
        cx: &mut Context<Self>,
    ) {
        if let ResultGridInner::Tab(tab) = &mut self.inner {
            let (connection_name, engine, access) = match connection {
                Some(c) => (c.name.clone(), c.engine, c.access_mode),
                None => (key.connection_id.clone(), EngineKind::Sqlite, AccessMode::ReadOnly),
            };
            tab.export_ctx = Some(ResultExportContext {
                connection_id: key.connection_id,
                connection_name,
                database: key.database,
                engine,
                access,
                manager: services.manager.clone(),
                runtime: services.runtime.clone(),
            });
            tab.grid.inspector_dirty = true;
            cx.notify();
        }
    }

    /// Updates engine/access/connection name when the connection config is edited.
    pub fn set_connection(&mut self, connection: &ConnectionConfig, cx: &mut Context<Self>) {
        if let ResultGridInner::Tab(tab) = &mut self.inner
            && let Some(ctx) = &mut tab.export_ctx
        {
            ctx.connection_name = connection.name.clone();
            ctx.access = connection.access_mode;
            tab.grid.inspector_dirty = true;
            cx.notify();
        }
    }

    /// Returns the `CellInspector` entity in `Tab` mode (`None` in `Compact` mode).
    pub fn inspector(&self) -> Option<&Entity<CellInspector>> {
        match &self.inner {
            ResultGridInner::Tab(tab) => Some(&tab.grid.inspector),
            ResultGridInner::Compact(_) => None,
        }
    }

    /// Whether `RightDock` `Inspector` is currently open for this tab.
    pub fn is_inspector_open(&self) -> bool {
        self.mode().shows_chrome()
            && match &self.inner {
                ResultGridInner::Tab(tab) => tab.grid.inspector_open,
                ResultGridInner::Compact(_) => false,
            }
    }

    /// Updates the dock-synced open flag for the toolbar `Inspector` button.
    pub fn set_inspector_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if let ResultGridInner::Tab(tab) = &mut self.inner
            && tab.grid.inspector_open != open
        {
            tab.grid.inspector_open = open;
            cx.notify();
        }
    }

    /// Pushes a fresh [`InspectorSnapshot`] into [`CellInspector`] when `inspector_dirty` is set.
    pub fn sync_inspector_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.inner, ResultGridInner::Tab(_)) {
            sync_inspector_if_needed(self, window, cx);
        }
    }

    /// Whether an export is currently running in this tab.
    pub fn exporting(&self) -> bool {
        self.mode().shows_chrome()
            && match &self.inner {
                ResultGridInner::Tab(tab) => tab.export.running(),
                ResultGridInner::Compact(_) => false,
            }
    }

    /// Whether `Export` is available for this tab's result.
    pub fn can_export(&self) -> bool {
        self.mode().shows_chrome()
            && match &self.inner {
                ResultGridInner::Tab(tab) => {
                    !tab.export.running()
                        && !tab.result.columns.is_empty()
                        && tab.export_ctx.is_some()
                }
                ResultGridInner::Compact(_) => false,
            }
    }

    /// Opens the Export dialog for this result.
    pub fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.export_source();
        if let ResultGridInner::Tab(tab) = &mut self.inner {
            tab.export.open(source, window, cx);
        }
    }

    /// Whether an Export dialog is currently open on this view.
    pub fn has_export_dialog(&self) -> bool {
        self.export_dialog().is_some()
    }

    /// Open Export dialog entity, hoisted by `Shell::render`.
    pub fn export_dialog(&self) -> Option<Entity<ExportDialog>> {
        match &self.inner {
            ResultGridInner::Tab(tab) => tab.export.dialog(),
            ResultGridInner::Compact(_) => None,
        }
    }

    fn export_source(&self) -> Option<ExportSource> {
        let ResultGridInner::Tab(tab) = &self.inner else {
            return None;
        };
        if tab.result.columns.is_empty() {
            return None;
        }
        let ctx = tab.export_ctx.as_ref()?;
        Some(ExportSource {
            origin: ExportOrigin::Query {
                sql: String::new(),
                shown_rows: tab.result.rows.len(),
                truncated: tab.result.truncated,
            },
            engine: ctx.engine,
            subtitle: format!(
                "{} · {} ({})",
                ctx.database,
                ctx.connection_name,
                engine_label(ctx.engine)
            ),
            columns: tab.result.columns.clone(),
            rows: tab.result.rows.clone(),
            structure: None,
            manager: ctx.manager.clone(),
            connection_id: ctx.connection_id.clone(),
            database: ctx.database.clone(),
            runtime: ctx.runtime.clone(),
        })
    }

    fn render_compact(&self, compact: &CompactGrid, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        if compact.result.columns.is_empty() {
            return empty_state(&p, tr("No columns")).into_any_element();
        }
        let m = grid_metrics(cx);
        let widths = compact.widths_for(m);
        let header = data_grid::header_row_with_metrics(
            &p,
            m,
            compact.result.columns.iter().enumerate().map(|(c, column)| {
                data_grid::header_cell_with_metrics(
                    &p,
                    m,
                    c,
                    widths[c],
                    column,
                    column.is_primary_key,
                    None,
                )
            }),
        );
        let rows = uniform_list(
            "result-rows",
            compact.result.rows.len(),
            cx.processor(move |this, range: Range<usize>, window, cx| {
                let ResultGridInner::Compact(compact) = &this.inner else {
                    return Vec::new();
                };
                let p = palette(cx);
                let m = grid_metrics(cx);
                let widths = compact.widths_for(m);
                let columns = compact.result.columns.len();
                let span = data_grid::columns_in_view(&widths, &compact.h_scroll, window);
                range
                    .filter_map(|r| {
                        let row = compact.result.rows.get(r)?;
                        let cells = row
                            .iter()
                            .enumerate()
                            .skip(span.range.start)
                            .take(span.range.len())
                            .map(|(c, value)| {
                                let kind = classify_column(&compact.result.columns[c], value);
                                data_grid::body_cell_with_metrics(
                                    &p,
                                    r * columns + c,
                                    widths[c],
                                    value,
                                    BodyCellOptions {
                                        staged: false,
                                        selected_cell: false,
                                        highlight_bg: None,
                                        cell_px: m.cell_px,
                                        in_range: false,
                                    },
                                )
                                .child(data_grid::rich_cell_value(&p, kind, value, false))
                            });
                        Some(
                            data_grid::spanned_row(
                                data_grid::body_row_with_metrics(
                                    &p,
                                    r,
                                    data_grid::RowTone::Normal,
                                    m,
                                ),
                                &span,
                                cells,
                            )
                            .into_any_element(),
                        )
                    })
                    .collect()
            }),
        );
        data_grid::frame_resolved(
            cx,
            header,
            rows,
            None,
            GridFrameState {
                metrics: m,
                scroll_total_width: widths.iter().copied().sum(),
                list_scroll: &compact.list_scroll,
                h_scroll: &compact.h_scroll,
                wheel: &compact.wheel,
                gutter: data_grid::RowNumberGutter::simple(compact.result.rows.len()),
                body_menu: None,
                range_drag: None,
            },
        )
        .into_any_element()
    }

    /// The Result pane's header controls: Export, `Grid | JSON | CSV | XML`, Copy, Columns,
    /// Inspector and `⋯` (Compact Rows, plus whatever the pane is too narrow for). `None` for a
    /// compact preview.
    pub fn header_controls(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ResultGridInner::Tab(tab) = &self.inner else {
            return None;
        };
        let density = current_ui_prefs(cx).grid_density;
        let columns_popover = render_columns_popover_button(self, "result", 800.0, cx);
        let measured = f32::from(tab.toolbar_width.get());
        let toolbar_px = if measured > 0.0 { measured } else { 800.0 };
        // Leaves room for the icon, the title and the pane's close button.
        let available_right = (toolbar_px - 220.0).max(0.0);
        let right_spec = [
            (82.0, false), // 0: Export
            (92.0, false), // 1: Copy ▾
            (28.0, false), // 2: Inspector
            (28.0, true),  // 3: Columns (pinned: a popover needs its button)
            (28.0, true),  // 4: More menu (pinned)
            (180.0, false), // 5: Grid | JSON | CSV | XML (widest: folds first)
        ];
        let (inline_indices, overflow_indices) =
            partition_toolbar_actions(available_right, &right_spec, 8.0, 0.0);
        let is_inline = |idx: usize| inline_indices.contains(&idx);
        let can_export = self.can_export();
        let has_rows = !tab.result.rows.is_empty() && !tab.result.columns.is_empty();
        let (row_idx, col_idx) = tab.grid.selected_cell.unwrap_or((0, 0));
        let range_mode = !tab.grid.selection.is_empty() && !tab.grid.selection.is_single_cell();
        let selected_rows = tab.grid.selection.rows();
        let copy_rows = if selected_rows.len() >= 2 {
            selected_rows
        } else {
            vec![row_idx]
        };
        // A range's IN copy lists the range rows of `range_in_col`; a single cell its column.
        let in_col_idx = if range_mode {
            let order = tab
                .grid
                .visible_reading_order(&tab.result, grid_metrics(cx));
            range_in_col(
                &tab.grid.selection.columns(&order),
                tab.grid.selected_cell.map(|(_, c)| c),
            )
        } else {
            Some(col_idx)
        };
        let in_col = in_col_idx
            .and_then(|c| tab.result.columns.get(c))
            .map(|c| c.name.clone());

        let weak_copy = cx.entity().downgrade();
        let in_col_inline = in_col.clone();
        let copy_rows_inline = copy_rows.clone();
        let copy_menu = ghost_button("result-copy-menu", tr("Copy"), Some(IconName::Copy))
            .dropdown_caret(true)
            .flex_none()
            .disabled(!has_rows)
            .tooltip(tr("Copy cell or row"))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, cx| {
                build_copy_dropdown(
                    menu,
                    &weak_copy,
                    row_idx,
                    col_idx,
                    &copy_rows_inline,
                    range_mode,
                    in_col_inline.as_deref(),
                    window,
                    cx,
                )
            });

        let overflow_export = overflow_indices.contains(&0);
        let overflow_copy = overflow_indices.contains(&1);
        let overflow_inspector = overflow_indices.contains(&2);
        let overflow_text_mode = overflow_indices.contains(&5);
        let has_overflow =
            overflow_export || overflow_copy || overflow_inspector || overflow_text_mode;
        let text_mode = tab.grid.text_mode;
        let inspector_open = tab.grid.inspector_open;
        let weak_more = cx.entity().downgrade();
        let copy_rows_more = copy_rows;
        let more_menu = icon_button("result-more-actions", IconName::Ellipsis, tr("More actions"))
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                if overflow_export {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Export…"))
                            .icon(IconName::Download)
                            .disabled(!can_export)
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| this.open_export(window, cx)).ok();
                            }),
                    );
                }
                if overflow_copy {
                    if has_rows {
                        let w_sub = weak_more.clone();
                        let col_sub = in_col.clone();
                        let rows_sub = copy_rows_more.clone();
                        menu = menu.submenu(tr("Copy"), window, cx, move |sub, window, cx| {
                            build_copy_dropdown(
                                sub,
                                &w_sub,
                                row_idx,
                                col_idx,
                                &rows_sub,
                                range_mode,
                                col_sub.as_deref(),
                                window,
                                cx,
                            )
                        });
                    } else {
                        menu = menu.item(
                            MenuItem::new(tr("Copy"))
                                .icon(IconName::Copy)
                                .disabled(true),
                        );
                    }
                }
                if overflow_inspector {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Inspector"))
                            .icon(IconName::PanelRight)
                            .checked(inspector_open)
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| toggle_inspector_from_ui(this, window, cx))
                                    .ok();
                            }),
                    );
                }
                if overflow_text_mode {
                    let w_sub = weak_more.clone();
                    menu = menu.submenu(tr("View as"), window, cx, move |mut sub, _, _| {
                        for (mode, label) in [
                            (ResultTextMode::Grid, tr("Grid")),
                            (ResultTextMode::Json, "JSON"),
                            (ResultTextMode::Csv, "CSV"),
                            (ResultTextMode::Xml, "XML"),
                        ] {
                            let w = w_sub.clone();
                            sub = sub.item(
                                MenuItem::new(label)
                                    .checked(text_mode == mode)
                                    .on_click(move |_, window, cx| {
                                        w.update(cx, |this, cx| {
                                            set_text_mode(this, mode, window, cx)
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        sub
                    });
                }
                if has_overflow {
                    menu = menu.separator();
                }
                let w_density = weak_more.clone();
                menu.item(
                    MenuItem::new(tr("Compact Rows"))
                        .checked(density == GridDensity::Compact)
                        .on_click(move |_, _, cx| {
                            w_density
                                .update(cx, |_, cx| cx.emit(RequestCompactDensity))
                                .ok();
                        }),
                )
            });

        let inspector_toggle = icon_button(
            "result-toggle-inspector",
            IconName::PanelRight,
            tr("Toggle Inspector (Space)"),
        )
        .flex_none()
        .selected(tab.grid.inspector_open)
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            toggle_inspector_from_ui(this, window, cx);
        }));

        let p = palette(cx);
        let has_inline_foldable = [0, 1, 5].into_iter().any(is_inline);
        let text_mode_switch =
            is_inline(5).then(|| render_text_mode_switch(self, "result", cx));

        // Not shrinkable: the header's controls box is right-aligned, so any overflow spills off
        // its left and `⋯` (last) stays visible.
        Some(div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .when(is_inline(0), |d| {
                d.child(
                    ghost_button("result-export", tr("Export"), Some(IconName::Download))
                        .flex_none()
                        .disabled(!can_export)
                        .tooltip(if can_export {
                            tr("Export query results")
                        } else {
                            tr("No exportable rows")
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_export(window, cx);
                        })),
                )
            })
            .children(text_mode_switch)
            .when(is_inline(1), |d| d.child(copy_menu))
            .when(has_inline_foldable, |d| {
                d.child(div().w(px(1.)).h(px(16.)).bg(rgb(p.border)))
            })
            .child(columns_popover)
            .when(is_inline(2), |d| d.child(inspector_toggle))
            .child(more_menu)
            .into_any_element())
    }

    fn render_status_footer(
        &self,
        tab: &TabGrid,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let measured = f32::from(tab.toolbar_width.get());
        let footer_w = if measured > 0.0 {
            measured
        } else {
            tab.grid.effective_grid_viewport_px(window)
        };
        render_result_status_footer(
            self,
            &tab.result,
            false,
            footer_w,
            tab.status.as_deref(),
            "result",
            cx,
        )
    }
}

pub(crate) fn format_result_footer_summary(result: &QueryResult, always_show_ms: bool) -> String {
    let rows = match result.rows.len() {
        1 => tr("1 row").to_string(),
        n => trf!("{n} rows", n = n),
    };
    let cols = match result.columns.len() {
        1 => tr("1 col").to_string(),
        n => trf!("{n} cols", n = n),
    };
    let mut summary = format!("{rows} · {cols}");
    if result.truncated {
        summary.push_str(" · ");
        summary.push_str(tr("truncated"));
    }
    if always_show_ms || result.execution_time_ms > 0 {
        summary.push_str(&format!(" · {} ms", result.execution_time_ms));
    }
    summary
}

pub(crate) fn render_result_status_footer<V: ResultGridHost>(
    host: &V,
    result: &QueryResult,
    always_show_ms: bool,
    footer_width_px: f32,
    copied_status: Option<&str>,
    id_prefix: &'static str,
    cx: &mut Context<V>,
) -> Div {
    let p = palette(cx);
    let summary = format_result_footer_summary(result, always_show_ms);
    let stats = host.grid_state().selection_stats(result, grid_metrics(cx));
    let weak = cx.entity().downgrade();
    // Hosts compare the status with the English text, so it is translated here.
    let status = copied_status
        .map(|s| (if s == "Copied" { tr("Copied") } else { s }).to_string());
    pane_footer_frame(&p)
        .overflow_hidden()
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(p.text))
                .child(summary),
        )
        .when_some(stats, |d, stats| {
            let w = weak.clone();
            d.child(quick_stats_pill(
                format!("{id_prefix}-quick-stats"),
                &stats,
                footer_width_px,
                &p,
                mono_font(cx),
                move |_, cx| {
                    w.update(cx, |this, cx| this.on_grid_status("Copied".into(), cx))
                        .ok();
                },
            ))
        })
        .child(div().flex_1().min_w_0())
        .when_some(status, |d, msg| {
            d.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(p.muted))
                    .child(msg),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn build_copy_dropdown(
    mut menu: Menu,
    weak: &WeakEntity<ResultGrid>,
    row_idx: usize,
    col_idx: usize,
    copy_rows: &[usize],
    range_mode: bool,
    col_name: Option<&str>,
    _window: &mut Window,
    _cx: &mut Context<Menu>,
) -> Menu {
    let w_cell = weak.clone();
    menu = menu
        .item(MenuItem::new(tr("Copy cell")).on_click(move |_, _, cx| {
            w_cell
                .update(cx, |this, cx| copy_result_cell(this, row_idx, col_idx, cx))
                .ok();
        }))
        .separator();
    let row_label = |format: &str| {
        if range_mode {
            trf!("Copy selection as {format}", format = format)
        } else if copy_rows.len() >= 2 {
            trf!("Copy {n} rows as {format}", n = copy_rows.len(), format = format)
        } else {
            trf!("Copy row as {format}", format = format)
        }
    };
    for (suffix, fmt) in [
        ("TSV", CopyFormat::Tsv),
        ("CSV", CopyFormat::Csv),
        ("JSON", CopyFormat::Json),
        ("Markdown", CopyFormat::Markdown),
        ("XML", CopyFormat::Xml),
        ("SQL INSERT", CopyFormat::SqlInsert),
        ("SQL UPDATE", CopyFormat::SqlUpdate),
    ] {
        let w = weak.clone();
        let rows = copy_rows.to_vec();
        let label = row_label(suffix);
        menu = menu.item(MenuItem::new(label).on_click(move |_, _, cx| {
            w.update(cx, |this, cx| {
                if range_mode {
                    copy_result_range(this, fmt, cx);
                } else {
                    copy_result_rows(this, &rows, fmt, Some(col_idx), cx);
                }
            })
            .ok();
        }));
    }
    let in_label = match col_name {
        Some(name) => trf!("Copy {column} as IN (…)", column = name),
        None => tr("Copy column as IN (…)").to_string(),
    };
    let w_in = weak.clone();
    menu.separator().item(MenuItem::new(in_label).on_click(move |_, _, cx| {
            w_in.update(cx, |this, cx| {
                if range_mode {
                    copy_result_range(this, CopyFormat::InList, cx);
                } else {
                    copy_result_column_in_list(this, col_idx, cx);
                }
            })
            .ok();
        }))
}

impl ResultGridHost for ResultGrid {
    fn result_data(&self) -> Option<&QueryResult> {
        match &self.inner {
            ResultGridInner::Compact(c) => Some(&c.result),
            ResultGridInner::Tab(tab) => Some(&tab.result),
        }
    }

    fn grid_state(&self) -> &ResultGridState {
        match &self.inner {
            ResultGridInner::Tab(tab) => &tab.grid,
            ResultGridInner::Compact(_) => unreachable!("ResultGridState is only used in Tab mode"),
        }
    }

    fn grid_state_mut(&mut self) -> &mut ResultGridState {
        match &mut self.inner {
            ResultGridInner::Tab(tab) => &mut tab.grid,
            ResultGridInner::Compact(_) => unreachable!("ResultGridState is only used in Tab mode"),
        }
    }

    fn engine(&self) -> EngineKind {
        match &self.inner {
            ResultGridInner::Tab(tab) => tab
                .export_ctx
                .as_ref()
                .map_or(EngineKind::Sqlite, |c| c.engine),
            ResultGridInner::Compact(_) => EngineKind::Sqlite,
        }
    }

    fn access(&self) -> AccessMode {
        match &self.inner {
            ResultGridInner::Tab(tab) => tab
                .export_ctx
                .as_ref()
                .map_or(AccessMode::ReadOnly, |c| c.access),
            ResultGridInner::Compact(_) => AccessMode::ReadOnly,
        }
    }

    fn database(&self) -> &str {
        match &self.inner {
            ResultGridInner::Tab(tab) => tab
                .export_ctx
                .as_ref()
                .map_or("", |c| c.database.as_str()),
            ResultGridInner::Compact(_) => "",
        }
    }

    fn on_grid_status(&mut self, msg: String, cx: &mut Context<Self>) {
        if let ResultGridInner::Tab(tab) = &mut self.inner {
            tab.status_seq = tab.status_seq.wrapping_add(1);
            let seq = tab.status_seq;
            tab.status = Some(msg);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COPIED_FEEDBACK_DELAY).await;
                this.update(cx, |this, cx| {
                    if let ResultGridInner::Tab(tab) = &mut this.inner
                        && tab.status_seq == seq
                    {
                        tab.status = None;
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
            cx.notify();
        }
    }

    fn on_inspector_toggle(&mut self, req: RequestInspectorToggle, cx: &mut Context<Self>) {
        cx.emit(req);
    }
}

impl Render for ResultGrid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let ResultGridInner::Tab(tab) = &self.inner
            && tab.grid.inspector_open
            && tab.grid.inspector_dirty
        {
            sync_inspector_if_needed(self, window, cx);
        }
        if let ResultGridInner::Tab(_) = &self.inner {
            sync_text_view(self, window, cx);
        }
        match &self.inner {
            ResultGridInner::Compact(compact) => self.render_compact(compact, cx),
            ResultGridInner::Tab(tab) => {
                let p = palette(cx);
                let width_probe =
                    data_grid::width_probe(tab.toolbar_width.clone(), cx.entity().downgrade());
                let body = if tab.grid.text_mode == ResultTextMode::Grid {
                    render_grid_frame(self, "result", window, cx)
                } else {
                    render_text_view(self, cx)
                };
                let toast = tab.export.render_toast(cx);
                let strip = tab.export.render_strip(cx);
                let footer = self.render_status_footer(tab, window, cx);
                div()
                    .size_full()
                    .min_w_0()
                    .overflow_hidden()
                    .relative()
                    .flex()
                    .flex_col()
                    .bg(rgb(p.panel))
                    .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                        if !this.on_grid_escape(window, cx) {
                            cx.propagate();
                        }
                    }))
                    .child(width_probe)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .relative()
                            .child(body)
                            .children(toast),
                    )
                    .children(strip)
                    .child(footer)
                    .into_any_element()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use manta_core::driver::{ColumnInfo, QueryResult, Value};

    use super::{ResultGrid, ResultGridMode};

    #[test]
    fn result_grid_compact_vs_tab_mode() {
        assert!(!ResultGridMode::Compact.shows_chrome());
        assert!(ResultGridMode::Tab.shows_chrome());

        let grid = ResultGrid::new_compact(QueryResult {
            columns: vec![ColumnInfo {
                name: "id".into(),
                data_type: "integer".into(),
                nullable: false,
                is_primary_key: true,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            rows: vec![vec![Value::Int(1)]],
            ..Default::default()
        });
        assert_eq!(grid.mode(), ResultGridMode::Compact);
        assert!(!grid.mode().shows_chrome());
    }

    #[test]
    fn result_grid_multi_row_selection_computes_quick_stats() {
        use manta_app::grid::{NumericStats, SelectionStats, SelectionStatsKind};
        use manta_app::row_ops::GridSelection;

        let result = QueryResult {
            columns: vec![
                ColumnInfo {
                    name: "id".into(),
                    data_type: "integer".into(),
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
                    name: "amount".into(),
                    data_type: "numeric".into(),
                    nullable: true,
                    is_primary_key: false,
                    default_value: None,
                    is_auto_generated: false,
                    origin: None,
                    is_generated: false,
                    on_update_expr: None,
                    enum_values: Vec::new(),
                },
            ],
            rows: vec![
                vec![Value::Int(1), Value::Int(10)],
                vec![Value::Int(2), Value::Int(20)],
                vec![Value::Int(3), Value::Int(30)],
            ],
            ..Default::default()
        };

        let mut selection = GridSelection::default();
        selection.select_cell(0, 1);
        selection.extend_to(2, 1);
        let stats = super::compute_result_selection_stats(&result, &selection, Some((2, 1)), Some(0));
        assert_eq!(
            stats,
            Some(SelectionStats {
                column: "amount".into(),
                kind: SelectionStatsKind::Numeric(NumericStats {
                    count: 3,
                    non_null: 3,
                    null_count: 0,
                    sum: 60.0,
                    avg: 20.0,
                    min: 10.0,
                    max: 30.0,
                }),
            })
        );

        // Fallback to first visible column when only rows are selected without a focused cell.
        let gutter_stats =
            super::compute_result_selection_stats(&result, &selection, None, Some(1));
        assert_eq!(
            gutter_stats.as_ref().map(|s| s.column.as_str()),
            Some("amount")
        );

        // Clearing back to 1 row returns None.
        selection.select_cell(0, 1);
        assert_eq!(
            super::compute_result_selection_stats(&result, &selection, Some((0, 1)), Some(0)),
            None
        );
    }

    #[test]
    fn result_grid_copy_selected_payload_parity() {
        use manta_app::row_ops::GridSelection;
        use manta_core::connection::EngineKind;

        let result = QueryResult {
            columns: vec![
                ColumnInfo {
                    name: "id".into(),
                    data_type: "integer".into(),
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
                    name: "name".into(),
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
            ],
            rows: vec![
                vec![Value::Int(1), Value::Text("alice".into())],
                vec![Value::Int(2), Value::Text("bob".into())],
                vec![Value::Int(3), Value::Text("carol".into())],
            ],
            ..Default::default()
        };

        let mut selection = GridSelection::default();
        selection.select_cell(1, 1);
        assert_eq!(
            super::copy_selected_payload(
                &result,
                EngineKind::Sqlite,
                &selection,
                Some((1, 1)),
                &[0, 1]
            ),
            Some("bob".to_string())
        );

        selection.extend_to(2, 1);
        // Range is scoped to column 1 only (header row for >= 2 rows).
        let multi = super::copy_selected_payload(
            &result,
            EngineKind::Sqlite,
            &selection,
            Some((2, 1)),
            &[0, 1],
        )
        .unwrap();
        assert_eq!(multi, "name\nbob\ncarol");
    }
}
