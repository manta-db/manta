//! A Table tab: the paged, virtualized data grid (sortable headers, WHERE bar, row detail,
//! inline edits staged until committed) and a Structure view powered by [`StructureEditor`].
//! A Schema tab hosts [`StructureEditor`] alone. All driver calls run on the tokio runtime.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, popover_frame, tooltip_sized};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use manta_app::ui::menu::{DropdownMenuExt as _, Menu, MenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable};
use manta_app::export::dialog::ExportOrigin;
use manta_app::fk_nav::{
    FkTarget, PeekSet, PeekState, fk_target, keys_for_column, referencing_target,
};
use manta_app::form::engine_label;
use manta_app::grid::{
    ResolvedColumns, RowIdentityMode, SelectionStats, column_editable, column_editable_for_mode,
    compute_selection_stats, edit_block_reason_for, edit_text, find_cells_visible,
    insert_block_reason, key_columns, next_sort, nudge_column_order, page_label,
    parse_cell_input, reorder_column_layout, replace_ignore_case, resolve_columns,
    row_identity_key, row_identity_mode, row_identity_notice, row_identity_tooltip,
    row_number_column_width_with_metrics, scroll_x_to_reveal_resolved, split_object_ref, thousands,
    total_pages, unhide_and_reveal_column, unmatched_edits_warning,
};
use manta_app::grid_copy::{
    CopyFormat, format_cell, format_draft_row, format_in_list, format_rows_with_col,
    format_selection, range_in_col,
};
use manta_app::grid_filter::{CompiledHighlights, HighlightColor};
use manta_app::rewind::store::RewindStore;
use manta_app::rewind::{capture_commit_snapshot, schema_supports_rewind};
use manta_app::rich_value::{RichKind, classify_column};
use manta_app::row_ops::{CellEdits, GridSelection, StagedChanges, parse_new_cell_input};
use manta_app::state::now_ms;
use manta_app::table_prefs::{ColumnLayoutPrefs, TablePrefsHandle, table_prefs_key};
use manta_app::ui::chrome::{
    ModalKind, TypeStyleExt, empty_state, modal_shell, modal_spec,
    pane_footer_frame, partition_toolbar_actions, segmented_switch, ui_rem,
};
use manta_app::ui::components::{
    composite, danger_button, ghost_button, icon_button, outline_button,
    primary_button,
};
use manta_app::ui::prefs::PageSize;
use manta_app::ui::shortcuts::{
    COPY_SHORTCUT_LABEL, CloseOverlay, CommitStaged, CopyGridCell, DELETE_SHORTCUT_LABEL,
    DeleteGridRows, ExtendSelectionDown, ExtendSelectionLeft, ExtendSelectionRight,
    ExtendSelectionUp, FindInGrid, PEEK_SHORTCUT_LABEL, PeekReference, SelectAllGridCells,
    SelectCellDown, SelectCellLeft, SelectCellRight, SelectCellUp, TABLE_GRID, ToggleInspector,
    UndoStaged,
};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, ui_scale_factor,
};
use manta_app::ui::tokens::{GridDensity, GridMetrics, Palette, TypeRole, highlight_tint};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::engine_spec::HiddenRowId;
use manta_core::driver::{
    ColumnInfo, DriverProvider as _, ObjectSchema, PageRequest, QueryResult, ReferencingKey,
    SortDirection, SortSpec, Value,
};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::{AbortHandle, JoinHandle};

use crate::Services;
use crate::run_history::RunHistory;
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
use crate::views::filter_bar::{FilterBar, FilterBarEvent};
use crate::views::fk_peek;
use crate::views::inline_picker::{InlinePicker, InlinePickerEvent, supports_inline_picker};
use crate::views::structure_editor::{StructureEditor, StructureEvent};

/// Reserved `PeekSet` slot for the cell-anchored peek popover (one at a time).
const POPOVER_SLOT: usize = usize::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Data,
    Structure,
}

/// Outcome of the last commit, shown in the bottom bar.
#[derive(Clone)]
enum CommitStatus {
    Done(String),
    /// Committed, but something needs the user's attention.
    Warning(String),
    Failed(String),
}

/// Identifies a row in the Table grid: either a staged draft row pinned at the top, or a
/// 0-based loaded page row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GridRow {
    Draft(u64),
    Loaded(usize),
}

/// The page currently shown, with the column widths computed when it arrived.
struct Page {
    result: QueryResult,
    widths_cache: RefCell<(GridMetrics, Vec<Pixels>)>,
}

impl Page {
    fn new(result: QueryResult, m: GridMetrics) -> Self {
        let widths = column_widths_with_metrics(&result, m);
        Self {
            result,
            widths_cache: RefCell::new((m, widths)),
        }
    }

    fn sampled_widths(&self, m: GridMetrics) -> Vec<f32> {
        let mut cache = self.widths_cache.borrow_mut();
        if cache.0 != m {
            cache.1 = column_widths_with_metrics(&self.result, m);
            cache.0 = m;
        }
        cache.1.iter().map(|w| f32::from(*w)).collect()
    }
}

pub struct TableView {
    key: WorktreeKey,
    engine: EngineKind,
    /// For the Export dialog's subtitle.
    connection_name: String,
    access: AccessMode,
    /// Driver object reference (see [`manta_app::grid::object_ref`]).
    object: String,
    /// A Schema tab: the inspector only, no data.
    inspector_only: bool,
    mode: Mode,
    schema: Loadable<ObjectSchema>,
    page: Option<Page>,
    page_error: Option<String>,
    loading: bool,
    offset: u64,
    /// Sort keys in priority order (Shift-click a header adds one).
    sort: Vec<SortSpec>,
    /// The WHERE filter of the shown page (already accepted by the policy check).
    filter: Option<String>,
    /// The filter strip opens on toggle; it also shows while a filter is applied.
    filter_open: bool,
    filter_bar: Entity<FilterBar>,
    compiled_highlights: CompiledHighlights,
    /// Rectangular cell-range selection over 0-based loaded page rows (whole rows from the
    /// gutter or Ctrl/Cmd+A); `selected_cell` is its active cell.
    selection: GridSelection,
    /// Selected draft row id (mutually exclusive with loaded-row `selection`).
    selected_draft: Option<u64>,
    selected_cell: Option<(GridRow, usize)>,
    /// Cell the grid body's context menu is for, set by the right-click that opens it.
    context_cell: Option<(GridRow, usize)>,
    /// Whether `Shell`'s `RightDock` is currently open on `Inspector` for this view.
    inspector_open: bool,
    inspector: Entity<CellInspector>,
    inspector_dirty: bool,
    grid_focus: FocusHandle,
    /// Per-table persisted column widths, pinned columns, and hidden columns.
    table_prefs: TablePrefsHandle,
    prefs_key: String,
    col_prefs: ColumnLayoutPrefs,
    columns_popover: Entity<ColumnsPopover>,
    columns_popover_open: bool,
    grid_viewport_width: Rc<Cell<Pixels>>,
    page_size: PageSize,
    page_input: Entity<InputState>,
    page_input_dirty: bool,
    /// Open cell-anchored peek popover: `((loaded_row, col), target)`.
    popover: Option<((usize, usize), FkTarget)>,
    /// Grid scroll offsets when `popover` opened; changing either closes it.
    popover_scroll: Option<(Pixels, Pixels)>,
    /// Open cell-anchored inline quick-picker (`Bool`, `Enum`, `Set`, `Date`, `Time`, `Timestamp`).
    inline_picker: Option<((GridRow, usize), Entity<InlinePicker>, Subscription)>,
    inline_picker_scroll: Option<(Pixels, Pixels)>,
    /// Cell (row, column) being edited in `edit_input`.
    editing: Option<(GridRow, usize)>,
    edit_input: Entity<InputState>,
    edit_error: Option<String>,
    /// Why the last activated cell could not be edited.
    edit_hint: Option<&'static str>,
    staged: StagedChanges,
    show_preview: bool,
    confirm_delete_commit: bool,
    confirm_cancel_focus: FocusHandle,
    confirm_trap_focus: FocusHandle,
    committing: bool,
    commit_status: Option<CommitStatus>,
    copied_seq: u64,
    /// [`Self::enriched_columns`] of the current page and schema; `None` once either changes.
    enriched_cache: Option<Rc<Vec<ColumnInfo>>>,
    /// Gutter tone of each row `render_rows` built this frame, keyed by display index.
    visible_tones: Rc<RefCell<HashMap<usize, data_grid::RowTone>>>,
    list_scroll: UniformListScrollHandle,
    pinned_list_scroll: UniformListScrollHandle,
    wheel: WheelGlide,
    h_scroll: ScrollHandle,
    /// The running page fetch; aborting it drops the driver future, which cancels the query.
    in_flight: Option<AbortHandle>,
    peeks: PeekSet,
    peek_tasks: HashMap<usize, AbortHandle>,
    referencing: Loadable<Vec<ReferencingKey>>,
    schema_tasks: Vec<AbortHandle>,
    structure: Option<(Entity<StructureEditor>, Subscription)>,
    schema_dirty: bool,
    available_tables: Vec<String>,
    history: Entity<RunHistory>,
    export: ExportController<Self>,
    pending_export: bool,
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    rewind: Arc<RewindStore>,
    rewind_count: usize,
    /// Find & Replace bar; `None` while closed.
    find: Option<FindBar>,
    /// Staged states before each change, newest last; Ctrl+Z restores them.
    undo: Vec<StagedChanges>,
    _subscriptions: Vec<Subscription>,
}

/// Most undo steps a Table tab keeps.
const UNDO_LIMIT: usize = 100;

/// Find & Replace over the loaded page's rows. Draft rows are not searched.
struct FindBar {
    query: Entity<InputState>,
    replace: Entity<InputState>,
    /// Matching loaded cells `(row, column)` in visual reading order.
    matches: Vec<(usize, usize)>,
    match_set: HashSet<(usize, usize)>,
    current: usize,
    /// Outcome of the last Replace.
    status: Option<String>,
    _subscriptions: [Subscription; 2],
}

/// Emitted when the user jumps to a referenced or referencing table from an FK affordance.
pub struct OpenJump(pub FkTarget);

impl EventEmitter<OpenJump> for TableView {}

/// Emitted when a schema change is committed in this table's [`StructureEditor`].
pub struct TableSchemaChanged {
    pub object: String,
}

impl EventEmitter<TableSchemaChanged> for TableView {}

/// Emitted when the SQLite native-guard banner requests opening a Query tab.
pub struct OpenQueryFromStructure {
    pub sql: String,
}

impl EventEmitter<OpenQueryFromStructure> for TableView {}

/// Emitted when the user clicks "Import" in the Table tab toolbar.
pub struct OpenImportData(pub String);

impl EventEmitter<OpenImportData> for TableView {}

/// Emitted when the user clicks "Rewind" in the Table tab toolbar.
pub struct OpenDataRewind(pub String);

impl EventEmitter<OpenDataRewind> for TableView {}

/// Emitted when the embedded [`StructureEditor`]'s uncommitted dirty state changes.
pub struct SchemaDirtyChanged;

impl EventEmitter<SchemaDirtyChanged> for TableView {}

/// Emitted when `TableView` asks `Shell` to toggle, open, close, or refresh `RightDock`'s
/// `Inspector` tab.
pub enum RequestInspectorToggle {
    Toggle,
    Open,
    Close,
    SyncDock,
}

impl EventEmitter<RequestInspectorToggle> for TableView {}

/// Emitted when the user toggles `Compact Rows` from `TableView`'s toolbar overflow menu.
pub struct RequestCompactDensity;

impl EventEmitter<RequestCompactDensity> for TableView {}
impl EventEmitter<HoistedModalChanged> for TableView {}

impl Drop for TableView {
    fn drop(&mut self) {
        if let Some(job) = self.in_flight.take() {
            job.abort();
        }
        for job in self.schema_tasks.drain(..) {
            job.abort();
        }
        for (_, job) in self.peek_tasks.drain() {
            job.abort();
        }
    }
}

impl TableView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        key: WorktreeKey,
        connection: &ConnectionConfig,
        object: String,
        inspector_only: bool,
        initial_filter: Option<String>,
        available_tables: Vec<String>,
        history: Entity<RunHistory>,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let prefs_key = table_prefs_key(&key.connection_id, &key.database, &object);
        let table_prefs = services.table_prefs.clone();
        let col_prefs = table_prefs.get(&prefs_key).columns;
        let page_size = current_ui_prefs(cx).default_page_size;
        let filter_bar = cx.new(|cx| {
            FilterBar::new(
                connection.engine,
                connection.access_mode,
                object.clone(),
                prefs_key.clone(),
                table_prefs.clone(),
                initial_filter.clone(),
                window,
                cx,
            )
        });
        let compiled_highlights = CompiledHighlights::compile(filter_bar.read(cx).highlights());
        let inspector = cx.new(|cx| CellInspector::new(window, cx));
        let columns_popover = cx.new(|cx| ColumnsPopover::new(Vec::new(), window, cx));
        let page_input = cx.new(|cx| InputState::new(window, cx).default_value("1"));
        let edit_input = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(
                &filter_bar,
                window,
                |this: &mut Self, _, event: &FilterBarEvent, window, cx| match event {
                    FilterBarEvent::ApplySql(sql) => {
                        if !this.committing {
                            this.filter = sql.clone();
                            this.offset = 0;
                            this.page_input_dirty = true;
                            this.close_inline_picker(window, cx);
                            this.load_page(cx);
                        }
                    }
                    FilterBarEvent::HighlightsChanged(rules) => {
                        this.compiled_highlights = CompiledHighlights::compile(rules);
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &inspector,
                window,
                |this: &mut Self, _, event: &CellInspectorEvent, window, cx| {
                    this.handle_inspector_event(event, window, cx);
                },
            ),
            cx.subscribe_in(
                &columns_popover,
                window,
                |this: &mut Self, _, event: &ColumnsPopoverEvent, window, cx| {
                    this.handle_columns_popover_event(event, window, cx);
                },
            ),
            cx.subscribe_in(
                &page_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        this.commit_page_jump(window, cx);
                    }
                    InputEvent::Blur => {
                        this.page_input_dirty = true;
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.subscribe(&edit_input, |this: &mut Self, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.finish_edit(cx);
                }
            }),
        ];
        let mut view = Self {
            key,
            engine: connection.engine,
            connection_name: connection.name.clone(),
            access: connection.access_mode,
            object,
            inspector_only,
            mode: if inspector_only {
                Mode::Structure
            } else {
                Mode::Data
            },
            schema: Loadable::Loading,
            page: None,
            page_error: None,
            loading: false,
            offset: 0,
            sort: Vec::new(),
            filter: initial_filter,
            filter_open: false,
            filter_bar,
            compiled_highlights,
            selection: GridSelection::default(),
            selected_draft: None,
            selected_cell: None,
            context_cell: None,
            inspector_open: false,
            inspector,
            inspector_dirty: false,
            grid_focus: cx.focus_handle(),
            table_prefs,
            prefs_key,
            col_prefs,
            columns_popover,
            columns_popover_open: false,
            grid_viewport_width: Rc::default(),
            page_size,
            page_input,
            page_input_dirty: false,
            popover: None,
            popover_scroll: None,
            inline_picker: None,
            inline_picker_scroll: None,
            editing: None,
            edit_input,
            edit_error: None,
            edit_hint: None,
            staged: StagedChanges::default(),
            show_preview: false,
            confirm_delete_commit: false,
            confirm_cancel_focus: cx.focus_handle(),
            confirm_trap_focus: cx.focus_handle(),
            committing: false,
            commit_status: None,
            copied_seq: 0,
            enriched_cache: None,
            visible_tones: Rc::default(),
            list_scroll: UniformListScrollHandle::new(),
            pinned_list_scroll: UniformListScrollHandle::new(),
            wheel: WheelGlide::default(),
            h_scroll: ScrollHandle::new(),
            in_flight: None,
            peeks: PeekSet::default(),
            peek_tasks: HashMap::new(),
            referencing: Loadable::Loading,
            schema_tasks: Vec::new(),
            structure: None,
            schema_dirty: false,
            available_tables,
            history,
            export: ExportController::new(|view: &mut Self| &mut view.export, Self::export_source),
            pending_export: false,
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            rewind: services.rewind.clone(),
            rewind_count: 0,
            find: None,
            undo: Vec::new(),
            _subscriptions: subscriptions,
        };
        view.load_schema(cx);
        view.refresh_rewind_count(cx);
        if !inspector_only {
            view.load_page(cx);
        }
        view
    }

    /// Takes the edited connection's access mode, which the filter, edit and commit checks
    /// read from here on (the engine never changes on edit).
    pub fn set_connection(&mut self, connection: &ConnectionConfig, cx: &mut Context<Self>) {
        self.access = connection.access_mode;
        self.connection_name = connection.name.clone();
        self.filter_bar
            .update(cx, |fb, cx| fb.set_access(connection.access_mode, cx));
        if let Some((editor, _)) = &self.structure {
            editor.update(cx, |e, cx| e.set_connection(connection, cx));
        }
        self.inspector_dirty = true;
        cx.notify();
    }

    /// Returns this view's driver object reference.
    pub fn object(&self) -> &str {
        &self.object
    }

    /// Returns this view's [`CellInspector`] entity for routing into `RightDock`.
    pub fn inspector(&self) -> &Entity<CellInspector> {
        &self.inspector
    }

    /// Returns `true` when this tab is showing its Data grid (and thus provides an inspector).
    pub fn is_data_mode(&self) -> bool {
        self.mode == Mode::Data && !self.inspector_only
    }

    /// Returns whether `Shell`'s `RightDock` is currently open on `Inspector` for this view.
    pub fn is_inspector_open(&self) -> bool {
        self.inspector_open
    }

    /// Updates the dock-synced open indicator for the toolbar `Inspector` button.
    pub fn set_inspector_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.inspector_open != open {
            self.inspector_open = open;
            cx.notify();
        }
    }

    /// Pushes a fresh [`InspectorSnapshot`] into [`CellInspector`] when `inspector_dirty` is set.
    pub fn sync_inspector_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.inspector_dirty {
            return;
        }
        self.inspector_dirty = false;
        let snapshot = self.build_inspector_snapshot();
        self.inspector
            .update(cx, |insp, cx| insp.set_snapshot(snapshot, window, cx));
    }

    /// Switches the view to Structure mode (used by `Open Structure` in the worktree tree).
    pub fn set_mode_structure(&mut self, cx: &mut Context<Self>) {
        self.set_mode(Mode::Structure, cx);
    }

    /// Updates this view after its table was renamed, clearing staged data and schema edits
    /// and reloading the introspected schema and current data page under `new_object`.
    pub fn rename_object(&mut self, new_object: String, cx: &mut Context<Self>) {
        self.object = new_object.clone();
        let prefs_key = table_prefs_key(&self.key.connection_id, &self.key.database, &new_object);
        self.prefs_key = prefs_key.clone();
        self.col_prefs = self.table_prefs.get(&prefs_key).columns;
        self.filter_bar
            .update(cx, |fb, cx| fb.set_object(new_object, prefs_key, cx));
        self.clear_staged_data_state(cx);
        self.page_error = None;
        self.offset = 0;
        self.page_input_dirty = true;
        self.h_scroll.set_offset(point(px(0.), px(0.)));
        self.filter_bar
            .update(cx, |fb, cx| fb.set_page_error(None, cx));
        self.structure = None;
        self.schema_dirty = false;
        self.load_schema(cx);
        if !self.inspector_only {
            self.load_page(cx);
        }
        cx.emit(SchemaDirtyChanged);
        cx.notify();
    }

    /// Clears staged row edits, resets paging to offset 0, and reloads the data grid after a
    /// table truncate.
    pub fn reload_after_truncate(&mut self, cx: &mut Context<Self>) {
        if self.inspector_only {
            return;
        }
        self.clear_staged_data_state(cx);
        self.offset = 0;
        self.page_input_dirty = true;
        self.load_page(cx);
    }

    /// Reloads persisted column layout preferences (e.g. after a global layout reset).
    pub fn reload_column_prefs(&mut self, cx: &mut Context<Self>) {
        self.col_prefs = self.table_prefs.get(&self.prefs_key).columns;
        self.cancel_inline_for_hidden_columns(true);
        self.h_scroll.set_offset(point(px(0.), px(0.)));
        self.refresh_find(cx);
        self.sync_columns_popover(cx);
        cx.notify();
    }

    /// Reloads schema and data when another tab for the same object committed DDL changes.
    pub fn refresh_after_external_schema_change(&mut self, cx: &mut Context<Self>) {
        self.load_schema(cx);
        if !self.inspector_only {
            self.load_page(cx);
        }
    }

    /// Returns `true` while cell edits, inserts or deletes are staged but not committed.
    pub fn has_staged_rows(&self) -> bool {
        !self.staged.is_empty()
    }

    /// Returns `true` when the embedded [`StructureEditor`] has uncommitted schema changes.
    pub fn has_dirty_schema(&self, cx: &App) -> bool {
        self.structure
            .as_ref()
            .is_some_and(|(editor, _)| editor.read(cx).has_changes())
    }

    /// Updates the selectable target tables forwarded to the embedded [`StructureEditor`].
    pub fn set_available_tables(&mut self, tables: Vec<String>, cx: &mut Context<Self>) {
        self.available_tables = tables.clone();
        if let Some((editor, _)) = &self.structure {
            editor.update(cx, |e, cx| e.set_available_tables(tables, cx));
        }
        cx.notify();
    }

    fn clear_staged_data_state(&mut self, cx: &mut Context<Self>) {
        self.staged.discard();
        self.undo.clear();
        self.selection.clear();
        self.selected_draft = None;
        self.selected_cell = None;
        self.editing = None;
        self.edit_error = None;
        self.edit_hint = None;
        self.inline_picker = None;
        self.inline_picker_scroll = None;
        self.show_preview = false;
        self.set_confirm_delete_commit(false, cx);
        self.commit_status = None;
        self.inspector_dirty = true;
        self.clear_peeks();
    }

    /// Whether an export is running in this tab.
    pub fn exporting(&self) -> bool {
        self.export.running()
    }

    /// Whether the Export button is enabled: Data mode, a current page, no export running.
    pub fn can_export(&self) -> bool {
        self.mode == Mode::Data && self.page_is_current() && !self.exporting()
    }

    /// A page is loaded and matches the filter, sort and offset in use: no fetch is in flight
    /// and the last one did not fail.
    fn page_is_current(&self) -> bool {
        self.page.is_some() && !self.loading && self.page_error.is_none()
    }

    /// Opens the Export dialog for the shown page's filter and sort.
    pub fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.export_source();
        self.export.open(source, window, cx);
    }

    /// Opens the Export dialog now if loaded (switching to Data mode if needed), or as soon as
    /// the initial page arrives.
    pub fn request_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inspector_only {
            return;
        }
        self.set_mode(Mode::Data, cx);
        if self.can_export() {
            self.pending_export = false;
            self.open_export(window, cx);
        } else if !self.exporting() {
            self.pending_export = true;
            if !self.loading && self.page.is_none() {
                self.load_page(cx);
            }
            cx.notify();
        }
    }

    /// Whether an Export dialog is currently open on this view.
    pub fn has_export_dialog(&self) -> bool {
        self.export.dialog().is_some()
    }

    /// Open Export dialog entity, hoisted by `Shell::render`.
    pub fn export_dialog(&self) -> Option<Entity<ExportDialog>> {
        self.export.dialog()
    }

    /// Whether the delete-commit confirmation modal is currently open.
    pub fn has_delete_commit_confirm(&self) -> bool {
        self.confirm_delete_commit
    }

    /// Reclaims focus onto the delete-commit confirmation modal's Cancel button.
    pub fn focus_delete_commit_confirm(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_cancel_focus.focus(window, cx);
    }

    fn set_confirm_delete_commit(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.confirm_delete_commit != open {
            self.confirm_delete_commit = open;
            cx.emit(HoistedModalChanged);
        }
    }

    /// What the Export dialog exports: the applied filter and sort, the shown page, and the
    /// loaded structure (for CREATE TABLE).
    fn export_source(&self) -> Option<ExportSource> {
        if !self.page_is_current() {
            return None;
        }
        let page = self.page.as_ref()?;
        let (_, name) = split_object_ref(self.engine, &self.object);
        let origin = ExportOrigin::Table {
            object: name.to_string(),
            qualified: self.object.clone(),
            filter: self.filter.clone().filter(|f| !f.trim().is_empty()),
            sort: self.sort.clone(),
            total: page.result.total_count,
            page_rows: page.result.rows.len(),
            page_start: self.offset,
            staged_edits: self.staged.len(),
        };
        Some(ExportSource {
            origin,
            engine: self.engine,
            subtitle: format!(
                "{} · {} ({})",
                self.object,
                self.connection_name,
                engine_label(self.engine)
            ),
            columns: page.result.columns.clone(),
            rows: page.result.rows.clone(),
            structure: match &self.schema {
                Loadable::Ready(schema) => Some(schema.clone()),
                _ => None,
            },
            manager: self.manager.clone(),
            connection_id: self.key.connection_id.clone(),
            database: self.key.database.clone(),
            runtime: self.runtime.clone(),
        })
    }

    /// Hands the result of a background job to `done` on the UI thread, then re-renders.
    /// An aborted job is dropped silently.
    fn on_done<T: Send + 'static>(
        cx: &mut Context<Self>,
        job: JoinHandle<Result<T, LoadError>>,
        done: impl FnOnce(&mut Self, Result<T, LoadError>, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(result) => result,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(LoadError::Other(trf!("background task failed: {err}", err = e))),
            };
            this.update(cx, |view, cx| {
                done(view, result, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn load_schema(&mut self, cx: &mut Context<Self>) {
        for job in self.schema_tasks.drain(..) {
            job.abort();
        }
        self.schema = Loadable::Loading;
        self.enriched_cache = None;
        self.referencing = Loadable::Loading;
        let manager = self.manager.clone();
        let (conn, db, object) = (
            self.key.connection_id.clone(),
            self.key.database.clone(),
            self.object.clone(),
        );
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            let summary = driver.get_schema(&db, Some(&object)).await?;
            summary
                .objects
                .into_iter()
                .next()
                .ok_or_else(|| LoadError::Other(trf!("object not found: {object}", object = object)))
        });
        self.schema_tasks.push(job.abort_handle());
        Self::on_done(cx, job, |view, result, cx| {
            view.schema = result.into();
            view.enriched_cache = None;
            if let Loadable::Ready(object) = &view.schema
                && let Some((editor, _)) = &view.structure
            {
                let object = object.clone();
                editor.update(cx, |e, cx| e.reload_schema(object, cx));
            }
            view.sync_filter_bar_columns(cx);
            view.sync_columns_popover(cx);
            view.inspector_dirty = true;
        });

        let manager = self.manager.clone();
        let (conn, db, object) = (
            self.key.connection_id.clone(),
            self.key.database.clone(),
            self.object.clone(),
        );
        let ref_job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.referencing_keys(&db, &object).await?)
        });
        self.schema_tasks.push(ref_job.abort_handle());
        Self::on_done(cx, ref_job, |view, result, _| {
            view.referencing = result.into();
            view.inspector_dirty = true;
        });
    }

    fn clear_peeks(&mut self) {
        self.peeks.clear();
        self.popover = None;
        self.popover_scroll = None;
        for (_, job) in self.peek_tasks.drain() {
            job.abort();
        }
    }

    fn scroll_offsets(&self) -> (Pixels, Pixels) {
        (
            self.list_scroll.0.borrow().base_handle.offset().y,
            self.h_scroll.offset().x,
        )
    }

    fn close_popover(&mut self, cx: &mut Context<Self>) {
        if self.popover.take().is_some() {
            self.popover_scroll = None;
            self.peeks.close(POPOVER_SLOT);
            if let Some(job) = self.peek_tasks.remove(&POPOVER_SLOT) {
                job.abort();
            }
            cx.notify();
        }
    }

    fn open_popover(&mut self, r: usize, c: usize, target: FkTarget, cx: &mut Context<Self>) {
        self.inline_picker = None;
        self.inline_picker_scroll = None;
        self.popover = Some(((r, c), target.clone()));
        self.popover_scroll = Some(self.scroll_offsets());
        self.start_peek(POPOVER_SLOT, target, cx);
    }

    fn peek_selected_cell(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_some() || self.inline_picker.is_some() || self.confirm_delete_commit {
            cx.propagate();
            return;
        }
        let Some((GridRow::Loaded(r), c)) = self.selected_cell else {
            return;
        };
        let (Some(page), Loadable::Ready(schema)) = (&self.page, &self.schema) else {
            return;
        };
        let Some(column) = page.result.columns.get(c) else {
            return;
        };
        let Some(shown_row) = self.row_values(r) else {
            return;
        };
        let Some(fk) = keys_for_column(schema, &column.name).first().copied() else {
            return;
        };
        if let Some(target) = fk_target(
            self.engine,
            self.access,
            &self.key.database,
            fk,
            &page.result.columns,
            &shown_row,
        ) {
            self.open_popover(r, c, target, cx);
        }
    }

    fn start_peek(&mut self, slot: usize, target: FkTarget, cx: &mut Context<Self>) {
        if let Some(job) = self.peek_tasks.remove(&slot) {
            job.abort();
        }
        let gen_id = self.peeks.open(slot);
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let request = PageRequest {
            object: target.object,
            limit: 1,
            offset: 0,
            sort: Vec::new(),
            filter: Some(target.filter),
            include_row_id: false,
            ..Default::default()
        };
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.fetch_page(&db, request).await?)
        });
        self.peek_tasks.insert(slot, job.abort_handle());
        Self::on_done(cx, job, move |view, result, _| {
            view.peeks
                .finish(slot, gen_id, result.map_err(|e| e.to_string()));
            view.inspector_dirty = true;
        });
        self.inspector_dirty = true;
        cx.notify();
    }

    fn toggle_peek(&mut self, slot: usize, target: FkTarget, cx: &mut Context<Self>) {
        if self.peeks.is_open(slot) {
            self.peeks.close(slot);
            if let Some(job) = self.peek_tasks.remove(&slot) {
                job.abort();
            }
            self.inspector_dirty = true;
            cx.notify();
        } else {
            self.start_peek(slot, target, cx);
        }
    }

    /// Fetches the page at `self.offset` with the current sort and filter, cancelling a
    /// fetch still running.
    fn load_page(&mut self, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.clear_peeks();
        self.inline_picker = None;
        self.inline_picker_scroll = None;
        if let Some(job) = self.in_flight.take() {
            job.abort();
        }
        self.loading = true;
        self.page_error = None;
        self.filter_bar
            .update(cx, |fb, cx| fb.set_page_error(None, cx));
        let include_row_id = match (&self.schema, self.engine) {
            (Loadable::Ready(schema), _) => matches!(
                row_identity_mode(self.engine, schema),
                Some(RowIdentityMode::SqliteRowId | RowIdentityMode::PostgresCtid)
            ),
            (_, engine)
                if engine
                    .spec()
                    .sql
                    .is_some_and(|s| s.hidden_row_id != HiddenRowId::None) =>
            {
                true
            }
            _ => false,
        };
        let request = PageRequest {
            object: self.object.clone(),
            limit: self.page_size.as_usize(),
            offset: self.offset,
            sort: self.sort.clone(),
            filter: self.filter.clone(),
            include_row_id,
            ..Default::default()
        };
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.fetch_page(&db, request).await?)
        });
        self.in_flight = Some(job.abort_handle());
        Self::on_done(cx, job, |view, result, cx| {
            view.in_flight = None;
            view.loading = false;
            match result {
                Ok(result) => {
                    let m = current_ui_prefs(cx)
                        .grid_density
                        .metrics(mono_font_size(cx), ui_scale_factor(cx));
                    view.page = Some(Page::new(result, m));
                    view.enriched_cache = None;
                    view.refresh_find(cx);
                    view.selection.clear();
                    if view
                        .selected_draft
                        .is_some_and(|id| view.staged.draft(id).is_none())
                    {
                        view.selected_draft = None;
                    }
                    view.selected_cell = None;
                    view.editing = None;
                    view.edit_error = None;
                    view.edit_hint = None;
                    view.page_input_dirty = true;
                    view.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
                    view.pinned_list_scroll
                        .scroll_to_item(0, ScrollStrategy::Top);
                    view.filter_bar
                        .update(cx, |fb, cx| fb.set_page_error(None, cx));
                    view.sync_filter_bar_columns(cx);
                    view.sync_columns_popover(cx);
                    view.inspector_dirty = true;
                }
                Err(err) => {
                    let msg = err.to_string();
                    view.pending_export = false;
                    view.page_error = Some(msg.clone());
                    view.filter_bar
                        .update(cx, |fb, cx| fb.set_page_error(Some(msg), cx));
                }
            }
        });
        cx.notify();
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            if mode == Mode::Structure {
                self.pending_export = false;
            }
            cx.emit(RequestInspectorToggle::SyncDock);
            cx.notify();
        }
    }

    fn toggle_sort(&mut self, column: &str, add: bool, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.sort = next_sort(&self.sort, column, add);
        self.offset = 0;
        self.page_input_dirty = true;
        self.load_page(cx);
    }

    fn set_single_sort(&mut self, column: &str, direction: SortDirection, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.sort = vec![SortSpec {
            column: column.to_string(),
            direction,
        }];
        self.offset = 0;
        self.page_input_dirty = true;
        self.load_page(cx);
    }

    fn clear_column_sort(&mut self, column: &str, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        let before = self.sort.len();
        self.sort.retain(|s| s.column != column);
        if self.sort.len() != before {
            self.offset = 0;
            self.page_input_dirty = true;
            self.load_page(cx);
        }
    }

    fn go_to_offset(&mut self, offset: u64, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.offset = offset;
        self.page_input_dirty = true;
        self.load_page(cx);
    }

    fn current_page_number(&self) -> u64 {
        let size = self.page_size.as_usize().max(1) as u64;
        (self.offset / size) + 1
    }

    fn set_page_size(&mut self, size: PageSize, cx: &mut Context<Self>) {
        if self.committing || self.page_size == size {
            return;
        }
        self.page_size = size;
        self.offset = 0;
        self.page_input_dirty = true;
        self.load_page(cx);
    }

    fn commit_page_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing || self.loading {
            return;
        }
        let current_page = self.current_page_number();
        let raw = self.page_input.read(cx).value().to_string();
        let total = self.page.as_ref().and_then(|p| p.result.total_count);
        let max_pages = total_pages(total, self.page_size.as_usize());
        let parsed = raw.trim().parse::<u64>().ok().filter(|&n| n >= 1);
        let target_page = match parsed {
            Some(n) => match max_pages {
                Some(max) => n.clamp(1, max),
                None => n,
            },
            None => {
                self.page_input
                    .update(cx, |s, cx| s.set_value(current_page.to_string(), window, cx));
                self.grid_focus.focus(window, cx);
                return;
            }
        };
        self.page_input_dirty = false;
        self.page_input
            .update(cx, |s, cx| s.set_value(target_page.to_string(), window, cx));
        let next_offset = (target_page - 1) * (self.page_size.as_usize() as u64);
        if next_offset != self.offset {
            self.go_to_offset(next_offset, cx);
        }
        self.grid_focus.focus(window, cx);
    }

    fn save_col_prefs(&self) {
        let layout = self.col_prefs.clone();
        self.table_prefs.update(&self.prefs_key, |prefs| {
            prefs.columns = layout;
        });
    }

    fn grid_metrics(&self, cx: &App) -> GridMetrics {
        current_ui_prefs(cx)
            .grid_density
            .metrics(mono_font_size(cx), ui_scale_factor(cx))
    }

    fn current_gutter_px(&self, m: GridMetrics) -> f32 {
        let draft_count = self.staged.inserts.len();
        let loaded_count = self.page.as_ref().map_or(0, |p| p.result.rows.len());
        row_number_column_width_with_metrics(
            self.offset + 1,
            draft_count + loaded_count,
            draft_count,
            m,
        )
    }

    fn effective_grid_viewport_px(&self, window: &Window) -> f32 {
        let measured = f32::from(self.grid_viewport_width.get());
        if measured > 0.0 {
            measured
        } else {
            (f32::from(window.viewport_size().width) - 260.0).max(320.0)
        }
    }

    fn resolve_page_columns(
        &self,
        page: &Page,
        viewport_px: f32,
        m: GridMetrics,
    ) -> ResolvedColumns {
        let sampled = page.sampled_widths(m);
        resolve_columns(
            &page.result.columns,
            &sampled,
            &self.col_prefs,
            viewport_px,
            self.current_gutter_px(m),
        )
    }

    fn resolve_current_columns_fallback(&self, cx: &App) -> Option<ResolvedColumns> {
        let page = self.page.as_ref()?;
        let measured = f32::from(self.grid_viewport_width.get());
        let viewport_px = if measured > 0.0 { measured } else { 960.0 };
        Some(self.resolve_page_columns(page, viewport_px, self.grid_metrics(cx)))
    }

    /// Name of the column an IN copy of the current range uses (see [`range_in_col`]).
    fn range_in_col_name(&self, cx: &App) -> Option<String> {
        let range_cols = self.selection.columns(&self.visible_reading_order(cx));
        let c = range_in_col(&range_cols, self.selected_cell.map(|(_, c)| c))?;
        Some(self.page.as_ref()?.result.columns.get(c)?.name.clone())
    }

    fn visible_reading_order(&self, cx: &App) -> Vec<usize> {
        let Some(resolved) = self.resolve_current_columns_fallback(cx) else {
            return Vec::new();
        };
        resolved
            .pinned_indices
            .into_iter()
            .chain(resolved.scroll_indices)
            .collect()
    }

    fn effective_scroll_viewport_px(
        &self,
        resolved: &ResolvedColumns,
        window: &Window,
        cx: &App,
    ) -> f32 {
        let bounds_w = f32::from(self.h_scroll.bounds().size.width);
        if bounds_w > 0.0 {
            return bounds_w;
        }
        (self.effective_grid_viewport_px(window)
            - self.current_gutter_px(self.grid_metrics(cx))
            - resolved.pinned_total_px)
            .max(1.0)
    }

    fn sync_columns_popover(&mut self, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            self.columns_popover
                .update(cx, |pop, cx| pop.set_columns(Vec::new(), cx));
            return;
        };
        let enriched = self.enriched_columns();
        let m = self.grid_metrics(cx);
        let resolved = self
            .resolve_current_columns_fallback(cx)
            .unwrap_or_else(|| self.resolve_page_columns(page, 960.0, m));
        let items: Vec<ColumnPopoverItem> =
            column_popover_items(&enriched, &self.col_prefs, &resolved);
        self.columns_popover
            .update(cx, |pop, cx| pop.set_columns(items, cx));
    }

    fn cancel_inline_for_hidden_columns(&mut self, clear_all: bool) {
        let cols = self.page.as_ref().map(|p| p.result.columns.as_slice());
        if let Some((_, col)) = self.editing
            && should_clear_inline_col(col, cols, &self.col_prefs.hidden, clear_all)
        {
            self.editing = None;
            self.edit_error = None;
        }
        if let Some(((_, col), ..)) = &self.inline_picker
            && should_clear_inline_col(*col, cols, &self.col_prefs.hidden, clear_all)
        {
            self.inline_picker = None;
            self.inline_picker_scroll = None;
        }
    }

    fn cancel_inline_for_moved_column(&mut self, col_name: &str) {
        let cols = self.page.as_ref().map(|p| p.result.columns.as_slice());
        let matches_moved = |col: usize| {
            cols.and_then(|c| c.get(col))
                .is_some_and(|c| c.name == col_name)
        };
        if let Some((_, col)) = self.editing
            && matches_moved(col)
        {
            self.editing = None;
            self.edit_error = None;
        }
        if let Some(((_, col), ..)) = &self.inline_picker
            && matches_moved(*col)
        {
            self.inline_picker = None;
            self.inline_picker_scroll = None;
        }
    }

    fn reorder_columns(
        &mut self,
        dragged_name: &str,
        target_name: &str,
        insert_after: bool,
        target_in_pinned: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &self.page else {
            return;
        };
        if !reorder_column_layout(
            &mut self.col_prefs,
            &page.result.columns,
            dragged_name,
            target_name,
            insert_after,
            target_in_pinned,
        ) {
            return;
        }
        self.cancel_inline_for_moved_column(dragged_name);
        self.save_col_prefs();
        self.refresh_find(cx);
        self.sync_columns_popover(cx);
        cx.notify();
    }

    fn nudge_column(&mut self, col_name: &str, delta: isize, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        if !nudge_column_order(&mut self.col_prefs, &page.result.columns, col_name, delta) {
            return;
        }
        self.cancel_inline_for_moved_column(col_name);
        self.save_col_prefs();
        self.refresh_find(cx);
        self.sync_columns_popover(cx);
        cx.notify();
    }

    fn toggle_column_visible(&mut self, col_name: &str, cx: &mut Context<Self>) {
        let Some(resolved) = self.resolve_current_columns_fallback(cx) else {
            return;
        };
        let visible_count = resolved.pinned_indices.len() + resolved.scroll_indices.len();
        if let Some(pos) = self.col_prefs.hidden.iter().position(|n| n == col_name) {
            self.col_prefs.hidden.remove(pos);
        } else if visible_count > 1 {
            self.col_prefs.hidden.push(col_name.to_string());
            self.cancel_inline_for_hidden_columns(false);
        } else {
            return;
        }
        self.save_col_prefs();
        self.refresh_find(cx);
        self.sync_columns_popover(cx);
        cx.notify();
    }

    fn toggle_column_pin(&mut self, col_name: &str, cx: &mut Context<Self>) {
        if let Some(pos) = self.col_prefs.pinned.iter().position(|n| n == col_name) {
            self.col_prefs.pinned.remove(pos);
        } else {
            self.col_prefs.hidden.retain(|n| n != col_name);
            self.col_prefs.pinned.push(col_name.to_string());
        }
        self.save_col_prefs();
        self.refresh_find(cx);
        self.sync_columns_popover(cx);
        cx.notify();
    }

    fn hide_column(&mut self, col_name: &str, cx: &mut Context<Self>) {
        let Some(resolved) = self.resolve_current_columns_fallback(cx) else {
            return;
        };
        let visible_count = resolved.pinned_indices.len() + resolved.scroll_indices.len();
        if visible_count <= 1 || self.col_prefs.hidden.iter().any(|n| n == col_name) {
            return;
        }
        self.col_prefs.hidden.push(col_name.to_string());
        self.cancel_inline_for_hidden_columns(false);
        self.save_col_prefs();
        self.refresh_find(cx);
        self.sync_columns_popover(cx);
        cx.notify();
    }

    fn reset_column_width(&mut self, col_name: &str, cx: &mut Context<Self>) {
        if self.col_prefs.widths.remove(col_name).is_some() {
            self.save_col_prefs();
            cx.notify();
        }
    }

    fn reveal_and_unhide_column(
        &mut self,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &self.page else {
            return;
        };
        if col >= page.result.columns.len() {
            return;
        }
        let m = self.grid_metrics(cx);
        let sampled = page.sampled_widths(m);
        let viewport_px = self.effective_grid_viewport_px(window);
        let gutter_px = self.current_gutter_px(m);
        let scrolled = -f32::from(self.h_scroll.offset().x);
        let approx_scroll_vp = {
            let bounds_w = f32::from(self.h_scroll.bounds().size.width);
            if bounds_w > 0.0 {
                bounds_w
            } else {
                (viewport_px - gutter_px).max(1.0)
            }
        };
        let (changed, resolved, _) = unhide_and_reveal_column(
            &page.result.columns,
            &sampled,
            &mut self.col_prefs,
            col,
            viewport_px,
            gutter_px,
            scrolled,
            approx_scroll_vp,
        );
        if changed {
            self.save_col_prefs();
            self.refresh_find(cx);
            self.sync_columns_popover(cx);
        }
        let scroll_vp = self.effective_scroll_viewport_px(&resolved, window, cx);
        let offset = self.h_scroll.offset();
        let cur_scrolled = -f32::from(offset.x);
        if let Some(target_x) = scroll_x_to_reveal_resolved(&resolved, col, cur_scrolled, scroll_vp)
            && target_x != cur_scrolled
        {
            self.h_scroll.set_offset(point(px(-target_x), offset.y));
        }
    }

    fn jump_to_column(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        if col >= page.result.columns.len() {
            return;
        }
        let target_row = match self.selected_cell {
            Some((r, _)) => Some(r),
            None => self
                .selected_draft
                .map(GridRow::Draft)
                .or_else(|| self.selection.rows().first().copied().map(GridRow::Loaded))
                .or_else(|| {
                    self.staged
                        .inserts
                        .first()
                        .map(|d| GridRow::Draft(d.id))
                        .or_else(|| (!page.result.rows.is_empty()).then_some(GridRow::Loaded(0)))
                }),
        };
        self.reveal_and_unhide_column(col, window, cx);
        if let Some(row) = target_row {
            match row {
                GridRow::Draft(id) => self.select_draft_cell(id, col, window, cx),
                GridRow::Loaded(r) => self.select_loaded_cell(r, col, window, cx),
            }
        }
        self.columns_popover_open = false;
        self.grid_focus.focus(window, cx);
        cx.notify();
    }

    fn handle_columns_popover_event(
        &mut self,
        event: &ColumnsPopoverEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ColumnsPopoverEvent::ToggleVisible(name) => self.toggle_column_visible(name, cx),
            ColumnsPopoverEvent::TogglePin(name) => self.toggle_column_pin(name, cx),
            ColumnsPopoverEvent::MoveColumnUp(name) => self.nudge_column(name, -1, cx),
            ColumnsPopoverEvent::MoveColumnDown(name) => self.nudge_column(name, 1, cx),
            ColumnsPopoverEvent::ShowAll => {
                if !self.col_prefs.hidden.is_empty() {
                    self.col_prefs.hidden.clear();
                    self.save_col_prefs();
                    self.refresh_find(cx);
                    self.sync_columns_popover(cx);
                    cx.notify();
                }
            }
            ColumnsPopoverEvent::PinPrimaryKeys => {
                let pk_names: Vec<String> = self
                    .enriched_columns()
                    .into_iter()
                    .filter(|c| c.is_primary_key)
                    .map(|c| c.name)
                    .collect();
                if pk_names.is_empty() {
                    return;
                }
                let mut next_pinned = pk_names.clone();
                for existing in &self.col_prefs.pinned {
                    if !next_pinned.iter().any(|p| p == existing) {
                        next_pinned.push(existing.clone());
                    }
                }
                self.col_prefs.pinned = next_pinned;
                self.col_prefs
                    .hidden
                    .retain(|h| !pk_names.iter().any(|p| p == h));
                self.save_col_prefs();
                self.refresh_find(cx);
                self.sync_columns_popover(cx);
                cx.notify();
            }
            ColumnsPopoverEvent::HideAllNullOnPage => {
                let Some(page) = &self.page else {
                    return;
                };
                if page.result.rows.is_empty() || page.result.columns.len() <= 1 {
                    return;
                }
                let row_count = page.result.rows.len();
                let col_count = page.result.columns.len();
                let shown_rows: Vec<Vec<Value>> =
                    (0..row_count).filter_map(|r| self.row_values(r)).collect();
                let mut all_null_names = Vec::new();
                for (c, col) in page.result.columns.iter().enumerate() {
                    let is_all_null = shown_rows
                        .iter()
                        .all(|row| matches!(row.get(c), None | Some(Value::Null)));
                    if is_all_null {
                        all_null_names.push(col.name.clone());
                    }
                }
                if all_null_names.is_empty() {
                    return;
                }
                let mut next_hidden = self.col_prefs.hidden.clone();
                for name in all_null_names {
                    if !next_hidden.iter().any(|h| h == &name) {
                        next_hidden.push(name);
                    }
                }
                if next_hidden.len() >= col_count
                    && let Some(first) = page.result.columns.first()
                {
                    next_hidden.retain(|h| h != &first.name);
                }
                self.col_prefs.hidden = next_hidden;
                self.cancel_inline_for_hidden_columns(false);
                self.save_col_prefs();
                self.refresh_find(cx);
                self.sync_columns_popover(cx);
                cx.notify();
            }
            ColumnsPopoverEvent::ResetLayout => {
                self.col_prefs = ColumnLayoutPrefs::default();
                self.cancel_inline_for_hidden_columns(true);
                self.save_col_prefs();
                self.h_scroll.set_offset(point(px(0.), px(0.)));
                self.refresh_find(cx);
                self.sync_columns_popover(cx);
                cx.notify();
            }
            ColumnsPopoverEvent::JumpToColumn(col) => {
                self.jump_to_column(*col, window, cx);
            }
        }
    }

    fn row_identity_mode(&self) -> Option<RowIdentityMode> {
        match &self.schema {
            Loadable::Ready(schema) => row_identity_mode(self.engine, schema),
            _ => None,
        }
    }

    fn uses_limit_one(&self) -> bool {
        matches!(
            self.row_identity_mode(),
            Some(RowIdentityMode::AllColumnsLimitOne)
        )
    }

    fn row_identity_for(&self, row: usize) -> Option<Vec<(String, Value)>> {
        let (Some(mode), Some(page)) = (self.row_identity_mode(), &self.page) else {
            return None;
        };
        row_identity_key(&mode, &page.result, row)
    }

    /// Why cells cannot be edited right now (`None` when they can).
    fn edit_blocked(&self) -> Option<&'static str> {
        match &self.schema {
            Loadable::Ready(schema) => {
                if let Some(reason) = edit_block_reason_for(self.engine, schema, self.access) {
                    return Some(reason);
                }
                if matches!(
                    row_identity_mode(self.engine, schema),
                    Some(RowIdentityMode::SqliteRowId | RowIdentityMode::PostgresCtid)
                ) && self
                    .page
                    .as_ref()
                    .is_some_and(|p| !p.result.rows.is_empty() && p.result.row_ids.is_empty())
                {
                    return Some(tr("Table has no rowid/ctid and no primary key"));
                }
                None
            }
            Loadable::Loading => Some(tr("Loading the table structure…")),
            Loadable::Failed(_) => Some(tr("The table structure could not be loaded")),
        }
    }

    /// Why new rows cannot be inserted right now (`None` when they can).
    fn insert_blocked(&self) -> Option<&'static str> {
        match &self.schema {
            Loadable::Ready(schema) => insert_block_reason(schema, self.access),
            Loadable::Loading => Some(tr("Loading the table structure…")),
            Loadable::Failed(_) => Some(tr("The table structure could not be loaded")),
        }
    }

    /// Row-identity predicate of page row `row`, when the table is editable and the key is present.
    fn editable_row_pk(&self, row: usize) -> Option<Vec<(String, Value)>> {
        if self.edit_blocked().is_some() || self.committing {
            return None;
        }
        self.row_identity_for(row)
    }

    fn enriched_column(&self, col: &ColumnInfo) -> ColumnInfo {
        let schema_col = match &self.schema {
            Loadable::Ready(schema) => schema.columns.iter().find(|s| {
                if self
                    .engine
                    .spec()
                    .sql
                    .is_none_or(|sql| sql.case_insensitive_unquoted_idents)
                {
                    s.name.eq_ignore_ascii_case(&col.name)
                } else {
                    s.name == col.name
                }
            }),
            _ => None,
        };
        let Some(sc) = schema_col else {
            return col.clone();
        };
        ColumnInfo {
            name: col.name.clone(),
            data_type: if sc.data_type.is_empty() {
                col.data_type.clone()
            } else {
                sc.data_type.clone()
            },
            nullable: sc.nullable,
            is_primary_key: col.is_primary_key || sc.is_primary_key,
            default_value: sc
                .default_value
                .clone()
                .or_else(|| col.default_value.clone()),
            is_auto_generated: col.is_auto_generated || sc.is_auto_generated,
            origin: col.origin.clone().or_else(|| sc.origin.clone()),
            is_generated: col.is_generated || sc.is_generated,
            on_update_expr: sc
                .on_update_expr
                .clone()
                .or_else(|| col.on_update_expr.clone()),
            enum_values: if col.enum_values.is_empty() {
                sc.enum_values.clone()
            } else {
                col.enum_values.clone()
            },
        }
    }

    fn enriched_columns(&self) -> Vec<ColumnInfo> {
        if let Some(page) = &self.page {
            page.result
                .columns
                .iter()
                .map(|c| self.enriched_column(c))
                .collect()
        } else if let Loadable::Ready(schema) = &self.schema {
            schema.columns.clone()
        } else {
            Vec::new()
        }
    }

    /// [`Self::enriched_columns`], cached until the page or the schema changes.
    fn enriched_columns_rc(&mut self) -> Rc<Vec<ColumnInfo>> {
        if let Some(cols) = &self.enriched_cache {
            return cols.clone();
        }
        let cols = Rc::new(self.enriched_columns());
        self.enriched_cache = Some(cols.clone());
        cols
    }

    fn sync_filter_bar_columns(&mut self, cx: &mut Context<Self>) {
        let cols = self.enriched_columns();
        self.filter_bar.update(cx, |fb, cx| fb.set_columns(cols, cx));
    }

    fn close_inline_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline_picker.take().is_some() {
            self.inline_picker_scroll = None;
            self.grid_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn sync_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inspector_dirty = true;
        if self.inspector_open {
            self.sync_inspector_if_needed(window, cx);
        }
    }

    fn build_inspector_snapshot(&self) -> Option<InspectorSnapshot> {
        let page = self.page.as_ref()?;
        let enriched = self.enriched_columns();
        let (target_row, active_col) = match self.selected_cell {
            Some((row, col)) => (row, col),
            None => match self.selected_draft {
                Some(id) => (GridRow::Draft(id), 0),
                None => self
                    .selection
                    .rows()
                    .first()
                    .map(|&r| (GridRow::Loaded(r), 0))?,
            },
        };
        let active_col = active_col.min(enriched.len().saturating_sub(1));
        let schema = match &self.schema {
            Loadable::Ready(s) => Some(s.clone()),
            _ => None,
        };

        match target_row {
            GridRow::Draft(draft_id) => {
                let _draft = self.staged.draft(draft_id)?;
                let fields = enriched
                    .into_iter()
                    .map(|col| match self.staged.draft_value(draft_id, &col.name) {
                        Some(v) => (col, FieldState::Value(v.clone()), true),
                        None => (col, FieldState::Default, false),
                    })
                    .collect();
                Some(InspectorSnapshot {
                    target: InspectorTarget::Draft(draft_id),
                    row_label: trf!("Draft #{id}", id = draft_id),
                    active_col,
                    engine: self.engine,
                    access: self.access,
                    database: self.key.database.clone(),
                    schema,
                    fields,
                    locked_key_columns: Vec::new(),
                    edit_blocked: self.edit_blocked(),
                    insert_blocked: self.insert_blocked(),
                    committing: self.committing,
                    deleted: false,
                    peek_states: HashMap::new(),
                    referencing: ReferencingSnapshot::Ready(Vec::new()),
                })
            }
            GridRow::Loaded(r) => {
                let row = page.result.rows.get(r)?;
                let shown_row = self.row_values(r)?;
                let identity_mode = self.row_identity_mode();
                let locked_key_columns = identity_mode
                    .as_ref()
                    .map(|m| key_columns(m).to_vec())
                    .unwrap_or_default();
                let row_key = self.row_identity_for(r);
                let row_label = match (&identity_mode, &row_key) {
                    (
                        Some(
                            RowIdentityMode::PrimaryKey(_) | RowIdentityMode::UniqueIndex { .. },
                        ),
                        Some(pk),
                    ) if !pk.is_empty() => {
                        let vals: Vec<String> = pk.iter().map(|(_, v)| v.to_string()).collect();
                        format!("#{}", vals.join(", "))
                    }
                    _ => trf!("Row {n}", n = self.offset + r as u64 + 1),
                };
                let editable_pk = self.editable_row_pk(r);
                let deleted = row_key
                    .as_ref()
                    .is_some_and(|pk| self.staged.is_deleted(pk));
                let fields = enriched
                    .iter()
                    .enumerate()
                    .map(|(c, col)| {
                        let staged = (!deleted)
                            .then(|| {
                                editable_pk
                                    .as_ref()
                                    .and_then(|pk| self.staged.edits.get(pk, &col.name))
                            })
                            .flatten();
                        let val = if deleted {
                            row.get(c).cloned().unwrap_or(Value::Null)
                        } else {
                            staged
                                .cloned()
                                .or_else(|| row.get(c).cloned())
                                .unwrap_or(Value::Null)
                        };
                        (col.clone(), FieldState::Value(val), staged.is_some())
                    })
                    .collect();

                let mut peek_states = HashMap::new();
                if let Some(s) = &schema {
                    for fk_idx in 0..s.foreign_keys.len() {
                        if let Some(st) = self.peeks.get(fk_idx) {
                            peek_states.insert(fk_idx, st.clone());
                        }
                    }
                }

                let referencing = match &self.referencing {
                    Loadable::Loading => ReferencingSnapshot::Loading,
                    Loadable::Failed(err) => ReferencingSnapshot::Failed(err.to_string()),
                    Loadable::Ready(keys) => {
                        let entries = keys
                            .iter()
                            .filter_map(|key| {
                                let target = referencing_target(
                                    self.engine,
                                    self.access,
                                    &self.key.database,
                                    key,
                                    &page.result.columns,
                                    &shown_row,
                                )?;
                                let label =
                                    format!("{}.{}", target.table, key.columns.join(", "));
                                Some((label, target))
                            })
                            .collect();
                        ReferencingSnapshot::Ready(entries)
                    }
                };

                let is_read_only = self.access == AccessMode::ReadOnly
                    || schema.as_ref().is_some_and(|s| s.kind.contains("view"));
                let target = if is_read_only {
                    InspectorTarget::ReadOnly(r)
                } else {
                    InspectorTarget::Loaded(r)
                };
                Some(InspectorSnapshot {
                    target,
                    row_label,
                    active_col,
                    engine: self.engine,
                    access: self.access,
                    database: self.key.database.clone(),
                    schema,
                    fields,
                    locked_key_columns,
                    edit_blocked: self.edit_blocked(),
                    insert_blocked: self.insert_blocked(),
                    committing: self.committing,
                    deleted,
                    peek_states,
                    referencing,
                })
            }
        }
    }

    fn select_loaded_cell(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Clicking elsewhere abandons an unfinished edit or inline picker.
        self.editing = None;
        self.edit_error = None;
        self.edit_hint = None;
        self.inline_picker = None;
        self.inline_picker_scroll = None;
        self.selected_draft = None;
        let same_single = self.selection.len() == 1 && self.selection.contains(row);
        if !same_single {
            self.clear_peeks();
        } else {
            self.close_popover(cx);
        }
        self.selection.select_cell(row, col);
        self.selected_cell = Some((GridRow::Loaded(row), col));
        self.grid_focus.focus(window, cx);
        self.sync_inspector(window, cx);
        cx.notify();
    }

    fn select_draft_cell(
        &mut self,
        draft_id: u64,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing = None;
        self.edit_error = None;
        self.edit_hint = None;
        self.inline_picker = None;
        self.inline_picker_scroll = None;
        self.clear_peeks();
        self.selection.clear();
        self.selected_draft = Some(draft_id);
        self.selected_cell = Some((GridRow::Draft(draft_id), col));
        self.grid_focus.focus(window, cx);
        self.sync_inspector(window, cx);
        cx.notify();
    }

    /// Moves the selected cell `rows` down and `cols` right (negative: up/left), clamped to the
    /// grid, and scrolls it into view on both axes. Does nothing without a selected cell.
    /// With `extend` the range's focus moves (anchor stays) and never enters a draft row; from a
    /// selected draft it does nothing.
    fn move_selected_cell(
        &mut self,
        rows: isize,
        cols: isize,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing.is_some() || self.inline_picker.is_some() || self.confirm_delete_commit {
            cx.propagate();
            return;
        }
        let (Some(page), Some((row, col))) = (&self.page, self.selected_cell) else {
            return;
        };
        if extend && matches!(row, GridRow::Draft(_)) {
            return;
        }
        // Extending moves the range's focus corner, which Ctrl/Cmd+A leaves off the active cell.
        let (row, col) = match self.selection.focus() {
            Some((r, c)) if extend => (GridRow::Loaded(r), c),
            _ => (row, col),
        };
        let drafts: Vec<u64> = self.staged.inserts.iter().map(|d| d.id).collect();
        let total = drafts.len() + page.result.rows.len();
        let resolved = self.resolve_page_columns(
            page,
            self.effective_grid_viewport_px(window),
            self.grid_metrics(cx),
        );
        let visible_order: Vec<usize> = resolved
            .pinned_indices
            .iter()
            .chain(resolved.scroll_indices.iter())
            .copied()
            .collect();
        if total == 0 || visible_order.is_empty() {
            return;
        }
        let display = match row {
            GridRow::Draft(id) => match drafts.iter().position(|&d| d == id) {
                Some(i) => i,
                None => return,
            },
            GridRow::Loaded(r) => drafts.len() + r,
        };
        let mut display = display.saturating_add_signed(rows).min(total - 1);
        if extend {
            display = display.max(drafts.len());
            if display >= total {
                return;
            }
        }
        let col_pos = visible_order.iter().position(|&c| c == col).unwrap_or(0);
        let next_pos = col_pos
            .saturating_add_signed(cols)
            .min(visible_order.len() - 1);
        let col = visible_order[next_pos];
        match drafts.get(display) {
            Some(&id) => self.select_draft_cell(id, col, window, cx),
            None if extend && matches!(row, GridRow::Loaded(_)) => {
                self.extend_loaded_selection(display - drafts.len(), col, false, window, cx)
            }
            None => self.select_loaded_cell(display - drafts.len(), col, window, cx),
        }
        self.reveal_cell_resolved(display, col, &resolved, window, cx);
    }

    /// Scrolls so the cell at display row `display` (drafts first) and `col` is in view.
    fn reveal_cell_resolved(
        &mut self,
        display: usize,
        col: usize,
        resolved: &ResolvedColumns,
        window: &Window,
        cx: &App,
    ) {
        self.wheel.cancel();
        self.list_scroll
            .scroll_to_item(display, ScrollStrategy::Nearest);
        self.pinned_list_scroll
            .scroll_to_item(display, ScrollStrategy::Nearest);
        let offset = self.h_scroll.offset();
        let viewport = self.effective_scroll_viewport_px(resolved, window, cx);
        let scrolled = -f32::from(offset.x);
        if let Some(target) = scroll_x_to_reveal_resolved(resolved, col, scrolled, viewport)
            && target != scrolled
        {
            self.h_scroll.set_offset(point(px(-target), offset.y));
        }
    }

    /// Remembers `before` as an undo step when the staged changes differ from it.
    fn record_undo(&mut self, before: StagedChanges) {
        if before != self.staged {
            if self.undo.len() == UNDO_LIMIT {
                self.undo.remove(0);
            }
            self.undo.push(before);
        }
    }

    /// Restores the staged changes as they were before the last change.
    fn undo_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing || self.editing.is_some() {
            return;
        }
        let Some(prev) = self.undo.pop() else {
            return;
        };
        self.staged.restore(prev);
        if self
            .selected_draft
            .is_some_and(|id| self.staged.draft(id).is_none())
        {
            self.selected_draft = None;
        }
        if matches!(self.selected_cell, Some((GridRow::Draft(id), _)) if self.staged.draft(id).is_none())
        {
            self.selected_cell = None;
        }
        if self.staged.is_empty() {
            self.show_preview = false;
            self.set_confirm_delete_commit(false, cx);
        }
        self.commit_status = None;
        self.clear_peeks();
        self.inspector_dirty = true;
        self.refresh_find(cx);
        self.sync_inspector(window, cx);
        cx.notify();
    }

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != Mode::Data || self.page.is_none() {
            return;
        }
        if self.find.is_none() {
            let query = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find in page…")));
            let replace = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Replace with…")));
            let subscriptions = [
                cx.subscribe_in(
                    &query,
                    window,
                    |this: &mut Self, _, e: &InputEvent, window, cx| match e {
                        InputEvent::Change => {
                            this.refresh_find(cx);
                            if let Some(find) = &mut this.find {
                                find.current = 0;
                                find.status = None;
                            }
                            this.reveal_find_match(window, cx);
                        }
                        InputEvent::PressEnter { shift, .. } => {
                            this.step_find(if *shift { -1 } else { 1 }, window, cx)
                        }
                        _ => {}
                    },
                ),
                cx.subscribe_in(
                    &replace,
                    window,
                    |this: &mut Self, _, e: &InputEvent, window, cx| {
                        if matches!(e, InputEvent::PressEnter { .. }) {
                            this.replace_found(false, window, cx);
                        }
                    },
                ),
            ];
            self.find = Some(FindBar {
                query,
                replace,
                matches: Vec::new(),
                match_set: HashSet::new(),
                current: 0,
                status: None,
                _subscriptions: subscriptions,
            });
        }
        if let Some(find) = &self.find {
            find.query.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        self.grid_focus.focus(window, cx);
        cx.notify();
    }

    /// Recomputes the matches over visible columns of the loaded rows (staged edits applied).
    fn refresh_find(&mut self, cx: &App) {
        let Some(find) = &self.find else {
            return;
        };
        let needle = find.query.read(cx).value().to_string();
        let visible_order = self.visible_reading_order(cx);
        let matches = match &self.page {
            Some(page) if !visible_order.is_empty() && !needle.is_empty() => {
                let pk_cols: Vec<usize> = self
                    .row_identity_mode()
                    .map(|mode| {
                        key_columns(&mode)
                            .iter()
                            .filter_map(|name| {
                                page.result.columns.iter().position(|c| c.name == *name)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let key_matches_columns = !pk_cols.is_empty()
                    && pk_cols.len()
                        == self
                            .row_identity_mode()
                            .map_or(0, |m| key_columns(&m).len());
                if key_matches_columns || self.staged.edits.is_empty() {
                    find_cells_visible(
                        &page.result,
                        &self.staged.edits,
                        &pk_cols,
                        &visible_order,
                        &needle,
                    )
                } else {
                    let rows: Vec<Vec<Value>> = (0..page.result.rows.len())
                        .filter_map(|r| self.row_values(r))
                        .collect();
                    let shown_result = QueryResult {
                        columns: page.result.columns.clone(),
                        rows,
                        ..Default::default()
                    };
                    let empty_staged = CellEdits::default();
                    find_cells_visible(&shown_result, &empty_staged, &[], &visible_order, &needle)
                }
            }
            _ => Vec::new(),
        };
        let match_set: HashSet<(usize, usize)> = matches.iter().copied().collect();
        let Some(find) = &mut self.find else {
            return;
        };
        find.matches = matches;
        find.match_set = match_set;
        if find.current >= find.matches.len() {
            find.current = 0;
        }
    }

    fn step_find(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        let len = find.matches.len() as isize;
        if len == 0 {
            return;
        }
        find.current = (find.current as isize + delta).rem_euclid(len) as usize;
        self.reveal_find_match(window, cx);
    }

    /// Selects and scrolls to the current match, keeping the keyboard in the find box.
    fn reveal_find_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &self.find else {
            return;
        };
        let query = find.query.clone();
        if let Some(&(r, c)) = find.matches.get(find.current) {
            self.select_loaded_cell(r, c, window, cx);
            if let Some(page) = &self.page {
                let resolved = self.resolve_page_columns(
                    page,
                    self.effective_grid_viewport_px(window),
                    self.grid_metrics(cx),
                );
                self.reveal_cell_resolved(self.staged.inserts.len() + r, c, &resolved, window, cx);
            }
            query.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Stages the replacement in the current match (or every match) as ordinary cell edits.
    /// Cells that cannot be edited are skipped and counted.
    fn replace_found(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(find) = &self.find else {
            return;
        };
        let needle = find.query.read(cx).value().to_string();
        let with = find.replace.read(cx).value().to_string();
        if needle.is_empty() || self.committing {
            return;
        }
        let targets: Vec<(usize, usize)> = if all {
            find.matches.clone()
        } else {
            find.matches
                .get(find.current)
                .copied()
                .into_iter()
                .collect()
        };
        let before = self.staged.clone();
        let (mut replaced, mut skipped, mut reason) = (0usize, 0usize, None::<String>);
        for &(r, c) in &targets {
            if let Some(why) = self.cell_edit_block_reason(GridRow::Loaded(r), c) {
                skipped += 1;
                reason.get_or_insert_with(|| why.to_string());
                continue;
            }
            let (Some(pk), Some(page)) = (self.editable_row_pk(r), &self.page) else {
                skipped += 1;
                continue;
            };
            let col_name = page.result.columns[c].name.clone();
            let original = page.result.rows[r][c].clone();
            let text = edit_text(self.staged.edits.get(&pk, &col_name).unwrap_or(&original));
            let new_text = replace_ignore_case(&text, &needle, &with);
            if new_text == text {
                continue;
            }
            let edit = PendingInlineEdit::Loaded {
                pk,
                col_name,
                original: &original,
                text: &new_text,
            };
            match apply_inline_edit_to_staged(&mut self.staged, edit) {
                Ok(()) => replaced += 1,
                Err(err) => {
                    skipped += 1;
                    reason.get_or_insert(err);
                }
            }
        }
        self.record_undo(before);
        if replaced > 0 {
            self.commit_status = None;
            self.clear_peeks();
            self.inspector_dirty = true;
        }
        let target_idx = self.find.as_ref().map_or(0, |f| f.current);
        self.refresh_find(cx);
        let visible_order = self.visible_reading_order(cx);
        let Some(find) = &mut self.find else {
            return;
        };
        let mut status = trf!("Replaced {n}", n = replaced);
        if skipped > 0 {
            status.push_str(" · ");
            status.push_str(&trf!("skipped {n}", n = skipped));
            if let Some(why) = reason {
                status.push_str(&format!(": {why}"));
            }
        }
        find.status = Some(status);
        // A single Replace moves on to the next match after the cell it changed in reading order.
        if let (false, Some(&last)) = (all, targets.first()) {
            if !find.matches.is_empty() {
                let order_of = |cell: (usize, usize)| -> (usize, usize) {
                    let col_pos = visible_order
                        .iter()
                        .position(|&c| c == cell.1)
                        .unwrap_or(cell.1);
                    (cell.0, col_pos)
                };
                let last_ord = order_of(last);
                find.current = find
                    .matches
                    .iter()
                    .position(|&m| order_of(m) > last_ord)
                    .unwrap_or(if find.matches.contains(&last) {
                        (target_idx + 1) % find.matches.len()
                    } else {
                        0
                    });
            }
            self.reveal_find_match(window, cx);
        }
        cx.notify();
    }

    fn render_find_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let find = self.find.as_ref()?;
        let p = palette(cx);
        let has_query = !find.query.read(cx).value().is_empty();
        let count = match find.matches.len() {
            _ if !has_query => String::new(),
            0 => tr("No matches").to_string(),
            n => trf!("{current} of {total}", current = find.current + 1, total = n),
        };
        let can_replace = has_query
            && !find.matches.is_empty()
            && self.edit_blocked().is_none()
            && !self.committing;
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
                    icon_button(
                        "find-prev",
                        IconName::ArrowUp,
                        tr("Previous match (Shift+Enter)"),
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.step_find(-1, window, cx),
                    )),
                )
                .child(
                    icon_button("find-next", IconName::ArrowDown, tr("Next match (Enter)")).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.step_find(1, window, cx)
                        }),
                    ),
                )
                .child(
                    div()
                        .w(px(200.))
                        .child(Input::new(&find.replace).manta_input(InputSize::Regular)),
                )
                .child(
                    ghost_button("find-replace", tr("Replace"), None)
                        .disabled(!can_replace)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.replace_found(false, window, cx)
                        })),
                )
                .child(
                    ghost_button("find-replace-all", tr("Replace All"), None)
                        .disabled(!can_replace)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.replace_found(true, window, cx)
                        })),
                )
                .when_some(find.status.clone(), |d, status| {
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(p.muted))
                            .child(status),
                    )
                })
                .child(div().flex_1())
                .child(
                    icon_button("find-close", IconName::X, tr("Close (Esc)")).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.close_find(window, cx)),
                    ),
                ),
        )
    }

    fn ensure_cell_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_cell.is_none()
            && let Some(page) = &self.page
            && !page.result.columns.is_empty()
        {
            let first_col = self.visible_reading_order(cx).into_iter().next().unwrap_or(0);
            if let Some(first_draft) = self.staged.inserts.first() {
                self.select_draft_cell(first_draft.id, first_col, window, cx);
            } else if !page.result.rows.is_empty() {
                self.select_loaded_cell(0, first_col, window, cx);
            }
        }
    }

    fn open_inspector(
        &mut self,
        tab: InspectorTab,
        focus_inspector: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_cell_selected(window, cx);
        self.inspector
            .update(cx, |insp, cx| insp.set_tab(tab, window, cx));
        self.inspector_dirty = true;
        self.sync_inspector_if_needed(window, cx);
        if focus_inspector {
            self.inspector
                .update(cx, |insp, cx| insp.focus(window, cx));
        }
        cx.emit(RequestInspectorToggle::Open);
        cx.notify();
    }

    fn toggle_inspector_from_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_inline_picker(window, cx);
        if self.inspector_open {
            self.clear_peeks();
            self.grid_focus.focus(window, cx);
        } else {
            self.ensure_cell_selected(window, cx);
            self.inspector_dirty = true;
            self.sync_inspector_if_needed(window, cx);
        }
        cx.emit(RequestInspectorToggle::Toggle);
        cx.notify();
    }

    fn toggle_inspector_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() || self.inline_picker.is_some() || self.confirm_delete_commit {
            cx.propagate();
            return;
        }
        self.toggle_inspector_from_ui(window, cx);
    }

    fn cell_edit_block_reason(&self, row: GridRow, col: usize) -> Option<&'static str> {
        if self.committing {
            return Some(tr("Committing staged changes…"));
        }
        let page = self.page.as_ref()?;
        let col_info = page.result.columns.get(col)?;
        let enriched = self.enriched_column(col_info);
        match row {
            GridRow::Draft(_) => {
                if let Some(reason) = self.insert_blocked() {
                    return Some(reason);
                }
                if enriched.is_generated {
                    return Some(tr("Generated columns are read-only"));
                }
                None
            }
            GridRow::Loaded(r) => {
                let edit_blocked = self.edit_blocked();
                let pk = self.editable_row_pk(r);
                let is_deleted = pk.as_ref().is_some_and(|k| self.staged.is_deleted(k));
                let schema_columns = match &self.schema {
                    Loadable::Ready(s) => s.columns.as_slice(),
                    _ => &[],
                };
                let identity_mode = self.row_identity_mode();
                loaded_cell_edit_block_reason(
                    edit_blocked,
                    pk.is_some(),
                    is_deleted,
                    &enriched,
                    schema_columns,
                    identity_mode.as_ref(),
                )
            }
        }
    }

    fn activate_selected_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((row, col)) = self.selected_cell {
            self.activate_cell(row, col, window, cx);
        }
    }

    fn activate_cell(
        &mut self,
        row: GridRow,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.inline_picker = None;
        self.inline_picker_scroll = None;
        self.close_popover(cx);
        let Some(page) = &self.page else {
            return;
        };
        let Some(page_col) = page.result.columns.get(col) else {
            return;
        };
        let enriched = self.enriched_column(page_col);
        let current_val = match row {
            GridRow::Draft(draft_id) => self
                .staged
                .draft_value(draft_id, &enriched.name)
                .cloned()
                .unwrap_or(Value::Null),
            GridRow::Loaded(r) => self
                .row_values(r)
                .and_then(|vals| vals.get(col).cloned())
                .unwrap_or(Value::Null),
        };
        let kind = classify_column(&enriched, &current_val);
        if matches!(kind, RichKind::Json | RichKind::Array | RichKind::Binary) {
            match row {
                GridRow::Draft(id) => self.select_draft_cell(id, col, window, cx),
                GridRow::Loaded(r) => self.select_loaded_cell(r, col, window, cx),
            }
            self.open_inspector(InspectorTab::Cell, true, window, cx);
            return;
        }
        if let Some(reason) = self.cell_edit_block_reason(row, col) {
            self.edit_hint = Some(reason);
            cx.notify();
            return;
        }
        if supports_inline_picker(kind) {
            let nullable = enriched.nullable && !enriched.is_primary_key;
            let col_name = enriched.name.clone();
            let picker = cx.new(|cx| {
                InlinePicker::new(enriched, kind, current_val, nullable, window, cx)
            });
            let sub = cx.subscribe_in(
                &picker,
                window,
                move |this: &mut Self, _, event: &InlinePickerEvent, window, cx| match event {
                    InlinePickerEvent::Commit(val) => {
                        this.stage_value_for_cell(row, &col_name, val.clone(), window, cx);
                        this.close_inline_picker(window, cx);
                    }
                    InlinePickerEvent::Cancel => {
                        this.close_inline_picker(window, cx);
                    }
                },
            );
            self.inline_picker = Some(((row, col), picker, sub));
            self.inline_picker_scroll = Some(self.scroll_offsets());
            cx.notify();
            return;
        }
        self.start_edit(row, col, window, cx);
    }

    fn stage_value_for_cell(
        &mut self,
        row: GridRow,
        col_name: &str,
        value: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match row {
            GridRow::Draft(draft_id) => {
                if self.insert_blocked().is_some() || self.committing {
                    return;
                }
                let before = self.staged.clone();
                self.staged
                    .set_draft_value(draft_id, col_name.to_string(), value);
                self.record_undo(before);
                self.commit_status = None;
                self.clear_peeks();
                self.sync_inspector(window, cx);
                cx.notify();
            }
            GridRow::Loaded(r) => {
                let Some(pk) = self.editable_row_pk(r) else {
                    return;
                };
                if self.staged.is_deleted(&pk) {
                    return;
                }
                let Some(page) = &self.page else {
                    return;
                };
                let Some(col_idx) = page.result.columns.iter().position(|c| {
                    if self
                        .engine
                        .spec()
                        .sql
                        .is_none_or(|sql| sql.case_insensitive_unquoted_idents)
                    {
                        c.name.eq_ignore_ascii_case(col_name)
                    } else {
                        c.name == col_name
                    }
                }) else {
                    return;
                };
                let original = page.result.rows[r][col_idx].clone();
                let canonical_name = page.result.columns[col_idx].name.clone();
                let before = self.staged.clone();
                self.staged
                    .edits
                    .stage_against_original(pk, canonical_name, value, &original);
                self.record_undo(before);
                self.commit_status = None;
                self.clear_peeks();
                self.sync_inspector(window, cx);
                cx.notify();
            }
        }
    }

    fn handle_inspector_event(
        &mut self,
        event: &CellInspectorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .inspector
            .read(cx)
            .target()
            .map(|t| match t {
                InspectorTarget::Loaded(r) | InspectorTarget::ReadOnly(r) => GridRow::Loaded(r),
                InspectorTarget::Draft(id) => GridRow::Draft(id),
            })
            .or_else(|| self.selected_cell.map(|(row, _)| row));

        match event {
            CellInspectorEvent::StageValue { col, value } => {
                if let Some(row) = target {
                    self.stage_value_for_cell(row, col, value.clone(), window, cx);
                }
            }
            CellInspectorEvent::ClearDraftField { col } => {
                if let Some(GridRow::Draft(draft_id)) = target
                    && !self.committing
                    && self.insert_blocked().is_none()
                {
                    let before = self.staged.clone();
                    self.staged.clear_draft_value(draft_id, col);
                    self.record_undo(before);
                    self.commit_status = None;
                    self.sync_inspector(window, cx);
                    cx.notify();
                }
            }
            CellInspectorEvent::RevertCell { col } => {
                if let Some(GridRow::Loaded(r)) = target
                    && let Some(pk) = self.editable_row_pk(r)
                    && let Some(page) = &self.page
                    && let Some(col_idx) = page.result.columns.iter().position(|c| c.name == *col)
                {
                    let original = page.result.rows[r][col_idx].clone();
                    let before = self.staged.clone();
                    self.staged.edits.stage_against_original(
                        pk,
                        col.clone(),
                        original.clone(),
                        &original,
                    );
                    self.record_undo(before);
                    self.commit_status = None;
                    self.clear_peeks();
                    self.sync_inspector(window, cx);
                    cx.notify();
                }
            }
            CellInspectorEvent::Close => {
                self.clear_peeks();
                self.grid_focus.focus(window, cx);
                cx.emit(RequestInspectorToggle::Close);
                cx.notify();
            }
            CellInspectorEvent::SwitchTab(_) => {
                cx.notify();
            }
            CellInspectorEvent::FocusColumn(col) => {
                if let Some(row) = target {
                    self.reveal_and_unhide_column(*col, window, cx);
                    match row {
                        GridRow::Draft(id) => self.select_draft_cell(id, *col, window, cx),
                        GridRow::Loaded(r) => self.select_loaded_cell(r, *col, window, cx),
                    }
                    self.inspector
                        .update(cx, |insp, cx| insp.focus(window, cx));
                }
            }
            CellInspectorEvent::DuplicateRow => {
                if let Some(GridRow::Loaded(r)) = target {
                    self.duplicate_loaded_row(r, window, cx);
                }
            }
            CellInspectorEvent::CopyRow(fmt) => {
                let col = self.selected_cell.map(|(_, c)| c);
                match target {
                    Some(GridRow::Loaded(r)) => self.copy_loaded_rows(&[r], *fmt, col, cx),
                    Some(GridRow::Draft(id)) => self.copy_draft_row(id, *fmt, col, cx),
                    None => {}
                }
            }
            CellInspectorEvent::ToggleDeleteRow => {
                if let Some(GridRow::Loaded(r)) = target {
                    self.delete_or_toggle_loaded_rows(&[r], cx);
                    self.sync_inspector(window, cx);
                }
            }
            CellInspectorEvent::RemoveDraft => {
                if let Some(GridRow::Draft(id)) = target {
                    self.remove_draft(id, cx);
                    self.sync_inspector(window, cx);
                }
            }
            CellInspectorEvent::FollowFk(fk_target) => {
                cx.emit(OpenJump(fk_target.clone()));
            }
            CellInspectorEvent::PeekFk { slot, target } => {
                self.toggle_peek(*slot, target.clone(), cx);
                self.sync_inspector(window, cx);
            }
            CellInspectorEvent::CommitStaged => {
                self.handle_commit_staged(window, cx);
            }
        }
    }

    fn extend_loaded_selection(
        &mut self,
        row: usize,
        col: usize,
        whole_rows: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing = None;
        self.edit_error = None;
        self.edit_hint = None;
        self.inline_picker = None;
        self.inline_picker_scroll = None;
        self.selected_draft = None;
        self.clear_peeks();
        if let (true, Some((GridRow::Loaded(r), c))) =
            (self.selection.is_empty(), self.selected_cell)
        {
            self.selection.select_cell(r, c);
        }
        if whole_rows && !self.selection.is_whole_rows() {
            let anchor_row = self.selection.anchor().map_or(row, |(r, _)| r);
            self.selection.select_rows(anchor_row, col);
        }
        self.selection.extend_to(row, col);
        self.selected_cell = Some((GridRow::Loaded(row), col));
        self.grid_focus.focus(window, cx);
        self.sync_inspector(window, cx);
        cx.notify();
    }

    /// A range drag starting on loaded `(row, col)` anchors there, keeping the selection if it
    /// already does.
    fn loaded_range_drag_started(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection.anchor() != Some((row, col)) {
            self.select_loaded_cell(row, col, window, cx);
        }
    }

    /// A range drag over loaded `(row, col)` moves the focus there.
    fn loaded_range_drag_moved(
        &mut self,
        row: usize,
        col: usize,
        whole_rows: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection.focus() != Some((row, col)) {
            self.extend_loaded_selection(row, col, whole_rows, window, cx);
        }
    }

    /// A cell drag over display row `display_index`; over the drafts it clamps to the first
    /// loaded row, as drafts never join a range.
    fn cell_range_dragged(
        &mut self,
        display_index: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = display_index.saturating_sub(self.staged.inserts.len());
        if self
            .page
            .as_ref()
            .is_some_and(|p| row < p.result.rows.len())
        {
            self.loaded_range_drag_moved(row, col, false, window, cx);
        }
    }

    /// A gutter (whole-row) drag over `display_index`; drafts neither start nor join a range.
    fn gutter_row_dragged(
        &mut self,
        display_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft_count = self.staged.inserts.len();
        if display_index < draft_count || self.selected_draft.is_some() {
            return;
        }
        let row = display_index - draft_count;
        let col = self.selected_cell.map(|(_, c)| c).unwrap_or(0);
        self.loaded_range_drag_moved(row, col, true, window, cx);
    }

    fn loaded_cell_clicked(
        &mut self,
        row: usize,
        col: usize,
        click_count: usize,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing == Some((GridRow::Loaded(row), col)) {
            return;
        }
        if modifiers.shift {
            self.extend_loaded_selection(row, col, false, window, cx);
            return;
        }
        self.select_loaded_cell(row, col, window, cx);
        if click_count >= 2 {
            self.activate_cell(GridRow::Loaded(row), col, window, cx);
            cx.notify();
        }
    }

    fn gutter_row_clicked(
        &mut self,
        display_index: usize,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft_count = self.staged.inserts.len();
        if display_index < draft_count {
            let draft_id = self.staged.inserts[display_index].id;
            self.draft_cell_clicked(draft_id, 0, 1, window, cx);
        } else {
            let row = display_index - draft_count;
            let col = self.selected_cell.map(|(_, c)| c).unwrap_or(0);
            if modifiers.shift {
                self.extend_loaded_selection(row, col, true, window, cx);
            } else {
                self.select_loaded_cell(row, col, window, cx);
                self.selection.select_rows(row, col);
            }
        }
    }

    fn draft_cell_clicked(
        &mut self,
        draft_id: u64,
        col: usize,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing == Some((GridRow::Draft(draft_id), col)) {
            return;
        }
        self.select_draft_cell(draft_id, col, window, cx);
        if click_count >= 2 {
            self.activate_cell(GridRow::Draft(draft_id), col, window, cx);
            cx.notify();
        }
    }

    fn add_empty_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.insert_blocked().is_some() || self.committing || self.page.is_none() {
            return;
        }
        let before = self.staged.clone();
        let id = self.staged.add_empty_draft();
        self.record_undo(before);
        self.commit_status = None;
        self.select_draft_cell(id, 0, window, cx);
        self.open_inspector(InspectorTab::Row, false, window, cx);
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.pinned_list_scroll
            .scroll_to_item(0, ScrollStrategy::Top);
    }

    fn duplicate_loaded_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.insert_blocked().is_some() || self.committing {
            return;
        }
        let Some(shown_row) = self.row_values(row) else {
            return;
        };
        let (Some(page), Loadable::Ready(schema)) = (&self.page, &self.schema) else {
            return;
        };
        let before = self.staged.clone();
        let id =
            self.staged
                .add_duplicate_draft(self.engine, schema, &page.result.columns, &shown_row);
        self.record_undo(before);
        self.commit_status = None;
        self.select_draft_cell(id, 0, window, cx);
        self.open_inspector(InspectorTab::Row, false, window, cx);
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.pinned_list_scroll
            .scroll_to_item(0, ScrollStrategy::Top);
    }

    fn remove_draft(&mut self, draft_id: u64, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        let before = self.staged.clone();
        self.staged.remove_draft(draft_id);
        self.record_undo(before);
        if self.selected_draft == Some(draft_id) {
            self.selected_draft = None;
        }
        if matches!(self.selected_cell, Some((GridRow::Draft(id), _)) if id == draft_id) {
            self.selected_cell = None;
        }
        if matches!(self.editing, Some((GridRow::Draft(id), _)) if id == draft_id) {
            self.editing = None;
            self.edit_error = None;
        }
        if matches!(self.inline_picker, Some(((GridRow::Draft(id), _), ..)) if id == draft_id) {
            self.inline_picker = None;
            self.inline_picker_scroll = None;
        }
        if self.staged.is_empty() {
            self.show_preview = false;
            self.set_confirm_delete_commit(false, cx);
        }
        self.commit_status = None;
        self.inspector_dirty = true;
        cx.notify();
    }

    fn delete_or_toggle_loaded_rows(&mut self, rows: &[usize], cx: &mut Context<Self>) {
        if self.edit_blocked().is_some() || self.committing || rows.is_empty() {
            return;
        }
        let pks: Vec<Vec<(String, Value)>> = rows
            .iter()
            .filter_map(|&r| self.editable_row_pk(r))
            .collect();
        if pks.is_empty() {
            return;
        }
        let all_deleted = pks.iter().all(|pk| self.staged.is_deleted(pk));
        let before = self.staged.clone();
        if all_deleted {
            for pk in &pks {
                self.staged.unmark_deleted(pk);
            }
        } else {
            for pk in pks {
                self.staged.mark_deleted(pk);
            }
            if let Some((GridRow::Loaded(r), _)) = self.editing
                && rows.contains(&r)
            {
                self.editing = None;
                self.edit_error = None;
            }
        }
        self.record_undo(before);
        if self.staged.is_empty() {
            self.show_preview = false;
            self.set_confirm_delete_commit(false, cx);
        }
        self.clear_peeks();
        self.commit_status = None;
        self.inspector_dirty = true;
        cx.notify();
    }

    fn set_copied_status(&mut self, cx: &mut Context<Self>) {
        self.copied_seq = self.copied_seq.wrapping_add(1);
        let seq = self.copied_seq;
        self.commit_status = Some(CommitStatus::Done(tr("Copied").into()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FEEDBACK_DELAY).await;
            this.update(cx, |this, cx| {
                if this.copied_seq == seq
                    && matches!(&this.commit_status, Some(CommitStatus::Done(msg)) if msg == tr("Copied"))
                {
                    this.commit_status = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn copy_cell(&mut self, row: GridRow, col: usize, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let Some(column) = page.result.columns.get(col) else {
            return;
        };
        let text = match row {
            GridRow::Draft(draft_id) => match self.staged.draft_value(draft_id, &column.name) {
                Some(v) => format_cell(v),
                None => "DEFAULT".to_string(),
            },
            GridRow::Loaded(r) => {
                let Some(shown) = self.row_values(r) else {
                    return;
                };
                let Some(val) = shown.get(col) else {
                    return;
                };
                format_cell(val)
            }
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.set_copied_status(cx);
    }

    fn select_all_cells(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() || self.inline_picker.is_some() || self.confirm_delete_commit {
            cx.propagate();
            return;
        }
        let Some(page) = &self.page else {
            return;
        };
        let count = page.result.rows.len();
        if count == 0 {
            return;
        }
        let focus_col = match self.selected_cell {
            Some((_, c)) => c,
            None => {
                let resolved = self.resolve_page_columns(
                    page,
                    self.effective_grid_viewport_px(window),
                    self.grid_metrics(cx),
                );
                match resolved
                    .pinned_indices
                    .iter()
                    .chain(resolved.scroll_indices.iter())
                    .next()
                {
                    Some(&c) => c,
                    None => return,
                }
            }
        };
        self.selected_draft = None;
        self.clear_peeks();
        self.selection.select_all(count, focus_col);
        // Like Excel, the active cell stays put; without a loaded one it is the top-left cell.
        if !matches!(self.selected_cell, Some((GridRow::Loaded(_), _))) {
            self.selected_cell = Some((GridRow::Loaded(0), focus_col));
        }
        self.grid_focus.focus(window, cx);
        self.sync_inspector(window, cx);
        cx.notify();
    }

    fn copy_selected_cell(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_some() || self.inline_picker.is_some() || self.confirm_delete_commit {
            cx.propagate();
            return;
        }
        if !self.selection.is_empty() && !self.selection.is_single_cell() {
            self.copy_loaded_range(CopyFormat::Tsv, cx);
            return;
        }
        if let Some((row, col)) = self.selected_cell {
            self.copy_cell(row, col, cx);
        }
    }

    /// Copies the rectangular selection (see [`format_selection`] for how each format is scoped).
    fn copy_loaded_range(&mut self, format: CopyFormat, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let cols = self.enriched_columns();
        let rows = self.selection.rows();
        let shown: Vec<Vec<Value>> = rows.iter().filter_map(|&r| self.row_values(r)).collect();
        if shown.is_empty() {
            return;
        }
        let refs: Vec<&[Value]> = shown.iter().map(Vec::as_slice).collect();
        let range_cols = self.selection.columns(&self.visible_reading_order(cx));
        let focused_col = self
            .selected_cell
            .map(|(_, c)| c)
            .filter(|&c| c < page.result.columns.len());
        let text = format_selection(
            format,
            self.engine,
            &self.object,
            &cols,
            &refs,
            &range_cols,
            focused_col,
        );
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.set_copied_status(cx);
    }

    fn copy_loaded_rows(
        &mut self,
        rows: &[usize],
        format: CopyFormat,
        focused_col: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &self.page else {
            return;
        };
        let cols = self.enriched_columns();
        let shown: Vec<Vec<Value>> = rows.iter().filter_map(|&r| self.row_values(r)).collect();
        if shown.is_empty() {
            return;
        }
        let refs: Vec<&[Value]> = shown.iter().map(Vec::as_slice).collect();
        let col_idx = focused_col
            .or_else(|| self.selected_cell.map(|(_, c)| c))
            .filter(|&c| c < page.result.columns.len());
        let text = format_rows_with_col(format, self.engine, &self.object, &cols, &refs, col_idx);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.set_copied_status(cx);
    }

    fn copy_draft_row(
        &mut self,
        draft_id: u64,
        format: CopyFormat,
        focused_col: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = &self.page else {
            return;
        };
        let Some(draft) = self.staged.draft(draft_id) else {
            return;
        };
        let cols = self.enriched_columns();
        let text = if format == CopyFormat::InList {
            let col_idx = focused_col
                .or_else(|| self.selected_cell.map(|(_, c)| c))
                .unwrap_or(0);
            if let Some(col) = page.result.columns.get(col_idx) {
                let val = self
                    .staged
                    .draft_value(draft_id, &col.name)
                    .unwrap_or(&Value::Null);
                format_in_list(self.engine, &[val])
            } else {
                String::new()
            }
        } else {
            format_draft_row(format, self.engine, &self.object, &cols, draft)
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.set_copied_status(cx);
    }

    fn delete_selected_rows_action(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_some() || self.inline_picker.is_some() || self.confirm_delete_commit {
            cx.propagate();
            return;
        }
        if let Some(draft_id) = self.selected_draft {
            self.remove_draft(draft_id, cx);
            return;
        }
        if !self.selection.is_whole_rows() {
            return;
        }
        let rows = self.selection.rows();
        if !rows.is_empty() {
            self.delete_or_toggle_loaded_rows(&rows, cx);
        }
    }

    fn right_click_loaded_cell(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_cell = Some((GridRow::Loaded(row), col));
        self.inline_picker = None;
        self.inline_picker_scroll = None;
        let visible_order = self.visible_reading_order(cx);
        // Inside a range the range and its active cell stay; the menu targets `context_cell`.
        if self.selection.contains_cell(row, col, &visible_order) && !self.selection.is_single_cell() {
            self.editing = None;
            self.edit_error = None;
            self.edit_hint = None;
            self.selected_draft = None;
            self.grid_focus.focus(window, cx);
            self.sync_inspector(window, cx);
            cx.notify();
        } else {
            self.select_loaded_cell(row, col, window, cx);
        }
    }

    fn start_edit(
        &mut self,
        row: GridRow,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match row {
            GridRow::Draft(draft_id) => {
                if self.insert_blocked().is_some() || self.committing {
                    return;
                }
                let Some(page) = &self.page else {
                    return;
                };
                let Some(column) = page.result.columns.get(col) else {
                    return;
                };
                let text = self
                    .staged
                    .draft_value(draft_id, &column.name)
                    .map(edit_text)
                    .unwrap_or_default();
                self.editing = Some((GridRow::Draft(draft_id), col));
                self.edit_error = None;
                self.edit_hint = None;
                self.edit_input.update(cx, |input, cx| {
                    input.set_value(text, window, cx);
                    input.focus(window, cx);
                });
            }
            GridRow::Loaded(r) => {
                let Some(pk) = self.editable_row_pk(r) else {
                    return;
                };
                if self.staged.is_deleted(&pk) {
                    self.edit_hint = Some(tr("Restore row before editing"));
                    return;
                }
                let (Some(page), Loadable::Ready(schema), Some(mode)) =
                    (&self.page, &self.schema, self.row_identity_mode())
                else {
                    return;
                };
                let column = &page.result.columns[col].name;
                if !column_editable_for_mode(&schema.columns, &mode, column) {
                    self.edit_hint = Some(if matches!(mode, RowIdentityMode::UniqueIndex { .. }) {
                        tr("Unique key columns are read-only")
                    } else {
                        tr("Primary key columns are read-only")
                    });
                    return;
                }
                let original = &page.result.rows[r][col];
                let current = self.staged.edits.get(&pk, column).unwrap_or(original);
                let text = edit_text(current);
                self.editing = Some((GridRow::Loaded(r), col));
                self.edit_error = None;
                self.edit_input.update(cx, |input, cx| {
                    input.set_value(text, window, cx);
                    input.focus(window, cx);
                });
            }
        }
    }

    /// Enter in the cell editor: parse and stage the new cell value.
    fn finish_edit(&mut self, cx: &mut Context<Self>) {
        let Some((row, col)) = self.editing else {
            return;
        };
        let text = self.edit_input.read(cx).value().to_string();
        let before = self.staged.clone();
        let result = match row {
            GridRow::Draft(draft_id) => {
                let Some(page) = &self.page else {
                    self.editing = None;
                    cx.notify();
                    return;
                };
                let Some(col_info) = page.result.columns.get(col) else {
                    self.editing = None;
                    cx.notify();
                    return;
                };
                let col_name = col_info.name.clone();
                let data_type = match &self.schema {
                    Loadable::Ready(schema) => schema
                        .columns
                        .iter()
                        .find(|c| c.name == col_name)
                        .map(|c| c.data_type.as_str())
                        .unwrap_or(col_info.data_type.as_str()),
                    _ => col_info.data_type.as_str(),
                };
                apply_inline_edit_to_staged(
                    &mut self.staged,
                    PendingInlineEdit::Draft {
                        draft_id,
                        col_name,
                        data_type,
                        text: &text,
                    },
                )
            }
            GridRow::Loaded(r) => {
                let (Some(pk), Some(page)) = (self.editable_row_pk(r), &self.page) else {
                    self.editing = None;
                    cx.notify();
                    return;
                };
                let col_name = page.result.columns[col].name.clone();
                let original = page.result.rows[r][col].clone();
                apply_inline_edit_to_staged(
                    &mut self.staged,
                    PendingInlineEdit::Loaded {
                        pk,
                        col_name,
                        original: &original,
                        text: &text,
                    },
                )
            }
        };
        self.record_undo(before);
        match result {
            Ok(()) => {
                self.commit_status = None;
                self.editing = None;
                self.edit_error = None;
                self.clear_peeks();
                self.inspector_dirty = true;
            }
            Err(err) => self.edit_error = Some(err),
        }
        cx.notify();
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        self.edit_error = None;
        cx.notify();
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        let before = self.staged.clone();
        self.staged.discard();
        self.record_undo(before);
        self.selected_draft = None;
        if matches!(self.selected_cell, Some((GridRow::Draft(_), _))) {
            self.selected_cell = None;
        }
        if matches!(self.editing, Some((GridRow::Draft(_), _))) {
            self.editing = None;
            self.edit_error = None;
        }
        if matches!(self.inline_picker, Some(((GridRow::Draft(_), _), ..))) {
            self.inline_picker = None;
            self.inline_picker_scroll = None;
        }
        self.show_preview = false;
        self.set_confirm_delete_commit(false, cx);
        self.commit_status = None;
        self.clear_peeks();
        self.inspector_dirty = true;
        cx.notify();
    }

    fn handle_commit_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        if self.editing.is_some() {
            self.finish_edit(cx);
            if self.edit_error.is_some() {
                return;
            }
            if self.editing.is_none() {
                self.grid_focus.focus(window, cx);
            }
        }
        match plan_commit_staged(
            self.committing,
            &self.staged,
            self.edit_blocked(),
            self.insert_blocked(),
        ) {
            CommitPlan::Nothing | CommitPlan::Blocked => {}
            CommitPlan::ConfirmDeletes => {
                self.set_confirm_delete_commit(true, cx);
                self.confirm_cancel_focus.focus(window, cx);
                cx.notify();
            }
            CommitPlan::CommitNow => {
                self.commit(cx);
            }
        }
    }

    fn cancel_delete_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        if self.confirm_delete_commit {
            self.set_confirm_delete_commit(false, cx);
            self.grid_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_delete_commit {
            self.cancel_delete_commit(window, cx);
        } else if self.popover.is_some() {
            self.close_popover(cx);
            if self.mode == Mode::Data {
                self.grid_focus.focus(window, cx);
            }
        } else if self.inline_picker.is_some() {
            self.close_inline_picker(window, cx);
        } else if self.columns_popover_open {
            self.columns_popover_open = false;
            if self.mode == Mode::Data {
                self.grid_focus.focus(window, cx);
            }
            cx.notify();
        } else if self.filter_bar.update(cx, |fb, cx| fb.close_popovers(cx)) {
            if self.mode == Mode::Data {
                self.grid_focus.focus(window, cx);
            }
        } else if self.find.is_some() {
            self.close_find(window, cx);
        } else if self.inspector_open {
            self.clear_peeks();
            if self.mode == Mode::Data {
                self.grid_focus.focus(window, cx);
            }
            cx.emit(RequestInspectorToggle::Close);
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    /// Applies every staged mutation (deletes, updates, inserts) in one atomic driver
    /// transaction. Staged changes stay visible while committing so there is no flicker and
    /// any failure (including background task failure) leaves them intact for retry.
    fn commit(&mut self, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        if self.editing.is_some() {
            self.finish_edit(cx);
            if self.edit_error.is_some() {
                return;
            }
        }
        if matches!(
            plan_commit_staged(
                self.committing,
                &self.staged,
                self.edit_blocked(),
                self.insert_blocked(),
            ),
            CommitPlan::Nothing | CommitPlan::Blocked
        ) {
            return;
        }
        self.committing = true;
        self.set_confirm_delete_commit(false, cx);
        self.editing = None;
        self.inline_picker = None;
        self.inline_picker_scroll = None;
        self.commit_status = None;
        self.filter_bar.update(cx, |fb, cx| fb.set_busy(true, cx));
        self.inspector_dirty = true;
        let mutations = self.staged.mutations_with_limit(self.uses_limit_one());
        let rewind_payload = match (&self.schema, &self.page) {
            (Loadable::Ready(schema), Some(page)) => {
                capture_commit_snapshot(self.engine, schema, &page.result, &self.staged)
            }
            _ => None,
        };
        let count = mutations.len();
        let manager = self.manager.clone();
        let (conn, db, object) = (
            self.key.connection_id.clone(),
            self.key.database.clone(),
            self.object.clone(),
        );
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.apply_mutations(&db, &object, &mutations).await?)
        });
        Self::on_done(cx, job, move |view, result, cx| {
            view.committing = false;
            view.filter_bar.update(cx, |fb, cx| fb.set_busy(false, cx));
            view.inspector_dirty = true;
            match result {
                Ok(affected) => {
                    if let Some(payload) = rewind_payload {
                        let rewind = view.rewind.clone();
                        let wk = view.key.clone();
                        let obj = view.object.clone();
                        let engine = view.engine;
                        let rec = view.runtime.spawn_blocking(move || {
                            let ts = now_ms();
                            let _ = rewind.record(&wk, &obj, engine, &payload, ts);
                            rewind.count_for_table(&wk, &obj, ts)
                        });
                        cx.spawn(async move |this, cx| {
                            if let Ok(n) = rec.await {
                                this.update(cx, |v, cx| {
                                    v.rewind_count = n;
                                    cx.notify();
                                })
                                .ok();
                            }
                        })
                        .detach();
                    }
                    view.staged.discard();
                    view.undo.clear();
                    view.selection.clear();
                    view.selected_draft = None;
                    view.selected_cell = None;
                    view.show_preview = false;
                    view.commit_status = Some(match unmatched_edits_warning(affected, count) {
                        Some(warning) => CommitStatus::Warning(trf!("Committed. {warning}", warning = warning)),
                        None => CommitStatus::Done(match (count, affected) {
                            (1, 1) => tr("Committed: 1 change (1 row affected)").to_string(),
                            (1, _) => trf!(
                                "Committed: 1 change ({rows} rows affected)",
                                rows = affected
                            ),
                            (_, 1) => trf!(
                                "Committed: {changes} changes (1 row affected)",
                                changes = count
                            ),
                            _ => trf!(
                                "Committed: {changes} changes ({rows} rows affected)",
                                changes = count,
                                rows = affected
                            ),
                        }),
                    });
                    view.load_page(cx);
                }
                Err(err) => {
                    view.commit_status = Some(CommitStatus::Failed(trf!("Commit failed: {err}", err = err)))
                }
            }
        });
        cx.notify();
    }

    /// Reloads the current page after an external import commits into this table.
    pub fn reload_after_import(&mut self, cx: &mut Context<Self>) {
        self.load_page(cx);
    }

    /// Reloads the current page and refreshes snapshot count after a Data Rewind restore.
    pub fn reload_after_rewind(&mut self, cx: &mut Context<Self>) {
        self.refresh_rewind_count(cx);
        self.load_page(cx);
    }

    fn refresh_rewind_count(&mut self, cx: &mut Context<Self>) {
        let rewind = self.rewind.clone();
        let wk = self.key.clone();
        let obj = self.object.clone();
        let job = self
            .runtime
            .spawn_blocking(move || rewind.count_for_table(&wk, &obj, now_ms()));
        cx.spawn(async move |this, cx| {
            if let Ok(n) = job.await {
                this.update(cx, |v, cx| {
                    v.rewind_count = n;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn can_rewind(&self) -> bool {
        !self.committing
            && matches!(&self.schema, Loadable::Ready(s) if schema_supports_rewind(s))
    }

    fn filter_applied(&self) -> bool {
        self.filter.as_deref().is_some_and(|f| !f.trim().is_empty())
    }

    fn can_import(&self) -> bool {
        let is_view = matches!(&self.schema, Loadable::Ready(s) if s.kind.contains("view"));
        self.access != AccessMode::ReadOnly && !is_view && !self.committing
    }

    /// Measures a container's width during prepaint and triggers one follow-up frame when
    /// it shifts beyond 0.5 px, so responsive layouts converge without infinite refreshes.
    fn width_probe(slot: Rc<Cell<Pixels>>, weak: WeakEntity<Self>) -> impl IntoElement {
        canvas(
            move |b, window, _| {
                let next = b.size.width;
                let prev = slot.get();
                slot.set(next);
                if width_probe_changed(prev, next) {
                    let weak = weak.clone();
                    window.on_next_frame(move |_, cx| {
                        weak.update(cx, |_, cx| cx.notify()).ok();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// The table's controls for its pane header: Data/Structure switch, filter toggle, `+ Row`,
    /// Columns, Commit (only with staged edits) and `⋯`, which holds the rest of the old toolbar
    /// row (and the switch when the pane is too narrow for it).
    pub fn header_controls(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let density = current_ui_prefs(cx).grid_density;
        let toggle = |id: &'static str, label: &'static str, mode: Mode| {
            MantaButton::new(id)
                .label(label)
                .ghost()
                .size(ButtonSize::Compact)
                .selected(self.mode == mode)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_mode(mode, cx)))
        };
        let add_disabled =
            self.insert_blocked().is_some() || self.committing || self.page.is_none();
        let add_tip = self
            .insert_blocked()
            .unwrap_or(tr("Insert a new draft row"));
        let add_row_btn = outline_button("table-add-row", tr("+ Row"), None)
            .flex_none()
            .disabled(add_disabled)
            .tooltip(add_tip)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.add_empty_row(window, cx)
            }));

        let measured = f32::from(self.grid_viewport_width.get());
        let viewport_px = if measured > 0.0 { measured } else { 800.0 };
        let resolved_cols = self.page.as_ref().map(|page| {
            self.resolve_page_columns(
                page,
                viewport_px,
                self.grid_metrics(cx),
            )
        });
        let total_cols = self.page.as_ref().map_or(0, |page| page.result.columns.len());
        let hidden_cols = resolved_cols.as_ref().map_or(0, |r| r.hidden_count);
        let pinned_cols = resolved_cols.as_ref().map_or(0, |r| r.pinned_indices.len());
        let shown_cols = total_cols.saturating_sub(hidden_cols);
        let cols_customized =
            hidden_cols > 0 || pinned_cols > 0 || !self.col_prefs.order.is_empty();
        let cols_tip = if hidden_cols > 0 {
            trf!(
                "Columns {shown}/{total}: show, hide, pin, or jump to columns",
                shown = shown_cols,
                total = total_cols
            )
        } else {
            tr("Columns: show, hide, pin, or jump to columns").to_string()
        };
        let weak_cols = cx.entity().downgrade();
        let cols_btn = icon_button("table-columns-btn", IconName::Columns3, tr("Columns"))
            .flex_none()
            .disabled(total_cols == 0)
            .selected(cols_customized)
            .tooltip(cols_tip);
        let columns_popover = Popover::new("table-columns-popover")
            .anchor(Anchor::TopLeft)
            .open(self.columns_popover_open)
            .on_open_change(move |is_open, window, cx| {
                weak_cols
                    .update(cx, |this, cx| {
                        if *is_open {
                            this.sync_columns_popover(cx);
                            this.columns_popover
                                .update(cx, |pop, cx| pop.clear_search(window, cx));
                            this.columns_popover_open = true;
                            cx.on_next_frame(window, |this, window, cx| {
                                if this.columns_popover_open {
                                    this.columns_popover
                                        .update(cx, |pop, cx| pop.focus_handle(cx).focus(window, cx));
                                }
                            });
                            cx.notify();
                        } else if this.columns_popover_open {
                            this.columns_popover_open = false;
                            cx.notify();
                        }
                    })
                    .ok();
            })
            .trigger(cols_btn)
            .map(|pop| popover_frame(pop, cx))
            .when(self.columns_popover_open, |pop| {
                pop.child(self.columns_popover.clone())
            });

        let copy_draft = self.selected_draft;
        let copy_rows = if copy_draft.is_none() {
            self.selection.rows()
        } else {
            Vec::new()
        };
        let has_copy_target =
            self.page.is_some() && (copy_draft.is_some() || !copy_rows.is_empty());
        let range_mode = copy_draft.is_none()
            && !self.selection.is_empty()
            && !self.selection.is_single_cell();
        let focused_col = self.selected_cell.map(|(_, c)| c);
        let in_col = if range_mode {
            self.range_in_col_name(cx)
        } else {
            focused_col
                .or(Some(0))
                .and_then(|c| self.page.as_ref()?.result.columns.get(c))
                .map(|c| c.name.clone())
        };
        let can_import = self.can_import();
        let can_export = self.can_export();
        let can_rewind = self.can_rewind();
        let rewind_label = if self.rewind_count > 0 {
            trf!("Rewind ({n})", n = self.rewind_count)
        } else {
            tr("Rewind").to_string()
        };
        let rewind_label = if manta_app::license::is_pro(cx) {
            rewind_label
        } else {
            format!("{rewind_label} · Pro")
        };

        let data_mode = self.mode == Mode::Data;
        let staged = !self.staged.is_empty() || self.committing;

        // Filter, `+ Row` and the switch fold into `⋯` (switch first); Columns,
        // Commit and `⋯` stay put so the pane's own close button is never pushed out.
        let commit_px = match self.staged.delete_count() {
            0 => 80.0,
            _ => 170.0,
        };
        // Commit is the primary action: it stays inline while the pane fits it next to Columns
        // and `⋯`, and otherwise becomes the first `⋯` item.
        let commit_inline = table_commit_inline(viewport_px, commit_px);
        let commit_folded = staged && !commit_inline;
        let deletes_now = self.staged.delete_count();
        let pinned_px = 28.0
            + if data_mode { 28.0 } else { 0.0 }
            + if staged && commit_inline { commit_px } else { 0.0 };
        let available = (viewport_px - 260.0 - pinned_px - 6.0 * 4.0).max(0.0);
        let data_px = |w: f32| if data_mode { w } else { 0.0 };
        let (_, folded) = partition_toolbar_actions(
            available,
            &[(data_px(28.0), false), (data_px(74.0), false), (140.0, false)],
            6.0,
            0.0,
        );
        let filter_folded = data_mode && folded.contains(&0);
        let add_folded = data_mode && folded.contains(&1);
        let switch_folded = folded.contains(&2);
        let show_switch = !self.inspector_only && !switch_folded;
        let show_more = data_mode || switch_folded;
        let (switch_in_menu, mode_now) = (switch_folded && !self.inspector_only, self.mode);
        let has_staged = !self.staged.is_empty();
        let filter_on = self.filter_open || self.filter_applied();
        let find_open = self.find.is_some();
        let has_page = self.page.is_some();
        let inspector_open = self.inspector_open;
        let committing = self.committing;
        let weak_more = cx.entity().downgrade();
        let more_menu = icon_button("table-more-actions", IconName::Ellipsis, tr("More actions"))
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                if commit_folded && data_mode {
                    let w = weak_more.clone();
                    menu = menu
                        .item(
                            MenuItem::new(match deletes_now {
                                0 => tr("Commit").to_string(),
                                1 => tr("Commit (1 delete)").to_string(),
                                n => trf!("Commit ({n} deletes)", n = n),
                            })
                            .disabled(committing)
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| this.handle_commit_staged(window, cx))
                                    .ok();
                            }),
                        )
                        .separator();
                }
                if switch_in_menu {
                    for (label, mode) in [(tr("Data"), Mode::Data), (tr("Structure"), Mode::Structure)] {
                        let w = weak_more.clone();
                        menu = menu.item(
                            MenuItem::new(label)
                                .checked(mode_now == mode)
                                .on_click(move |_, _, cx| {
                                    w.update(cx, |this, cx| this.set_mode(mode, cx)).ok();
                                }),
                        );
                    }
                    menu = menu.separator();
                }
                if !data_mode {
                    return menu;
                }
                if filter_folded {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Filter Rows"))
                            .icon(IconName::Funnel)
                            .checked(filter_on)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| {
                                    this.filter_open = !this.filter_open;
                                    cx.notify();
                                })
                                .ok();
                            }),
                    );
                }
                if add_folded {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Add Row"))
                            .disabled(add_disabled)
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| this.add_empty_row(window, cx)).ok();
                            }),
                    );
                }
                if has_staged {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Discard Staged Edits"))
                            .disabled(committing)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| this.discard(cx)).ok();
                            }),
                    );
                }
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Refresh"))
                        .icon(IconName::RefreshCw)
                        .disabled(committing)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| this.load_page(cx)).ok();
                        }),
                );
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Find"))
                        .icon(IconName::Search)
                        .checked(find_open)
                        .disabled(!has_page)
                        .on_click(move |_, window, cx| {
                            w.update(cx, |this, cx| {
                                if this.find.is_some() {
                                    this.close_find(window, cx)
                                } else {
                                    this.open_find(window, cx)
                                }
                            })
                            .ok();
                        }),
                );
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Inspector"))
                        .icon(IconName::PanelRight)
                        .checked(inspector_open)
                        .on_click(move |_, window, cx| {
                            w.update(cx, |this, cx| this.toggle_inspector_from_ui(window, cx))
                                .ok();
                        }),
                );
                menu = menu.separator();
                if has_copy_target {
                    let w_sub = weak_more.clone();
                    let rows_sub = copy_rows.clone();
                    let col_sub = in_col.clone();
                    let copy_label = if range_mode { tr("Copy Selection") } else { tr("Copy Selected") };
                    menu = menu.submenu(copy_label, window, cx, move |sub, _, _| {
                        full_copy_menu_entries(col_sub.as_deref())
                            .into_iter()
                            .fold(sub, |sub, (label, fmt)| {
                                let w = w_sub.clone();
                                let rows = rows_sub.clone();
                                sub.item(MenuItem::new(label).on_click(move |_, _, cx| {
                                    w.update(cx, |this, cx| {
                                        if let Some(draft_id) = copy_draft {
                                            this.copy_draft_row(draft_id, fmt, focused_col, cx);
                                        } else if range_mode {
                                            this.copy_loaded_range(fmt, cx);
                                        } else if !rows.is_empty() {
                                            this.copy_loaded_rows(&rows, fmt, focused_col, cx);
                                        }
                                    })
                                    .ok();
                                }))
                            })
                    });
                } else {
                    menu = menu.item(
                        MenuItem::new(tr("Copy Selected"))
                            .icon(IconName::Copy)
                            .disabled(true),
                    );
                }
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Import…"))
                        .icon(IconName::Upload)
                        .disabled(!can_import)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| {
                                cx.emit(OpenImportData(this.object.clone()));
                            })
                            .ok();
                        }),
                );
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Export…"))
                        .icon(IconName::Download)
                        .disabled(!can_export)
                        .on_click(move |_, window, cx| {
                            w.update(cx, |this, cx| this.open_export(window, cx)).ok();
                        }),
                );
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(rewind_label.clone())
                        .icon(IconName::Clock)
                        .disabled(!can_rewind)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| {
                                cx.emit(OpenDataRewind(this.object.clone()));
                            })
                            .ok();
                        }),
                );
                menu = menu.separator();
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

        let filter_applied = self.filter_applied();
        let filter_toggle = icon_button("table-filter-toggle", IconName::Funnel, tr("Filter rows"))
            .flex_none()
            .selected(self.filter_open || filter_applied)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.filter_open = !this.filter_open;
                cx.notify();
            }));
        let commit_btn = staged.then(|| {
            let deletes = self.staged.delete_count();
            if deletes > 0 {
                danger_button(
                    "staged-commit",
                    if deletes == 1 {
                        tr("Commit (1 delete)").to_string()
                    } else {
                        trf!("Commit ({n} deletes)", n = deletes)
                    },
                    None,
                )
            } else {
                primary_button("staged-commit", tr("Commit"), None)
            }
            .flex_none()
            .disabled(self.committing)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.handle_commit_staged(window, cx)
            }))
        });

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .when(show_switch, |d| {
                d.child(segmented_switch(
                    &p,
                    [
                        toggle("mode-data", tr("Data"), Mode::Data),
                        toggle("mode-structure", tr("Structure"), Mode::Structure),
                    ],
                ))
            })
            .when(data_mode, |d| {
                d.when(!filter_folded, |d| d.child(filter_toggle))
                    .when(!add_folded, |d| d.child(add_row_btn))
                    .child(columns_popover)
                    .children(commit_btn.filter(|_| commit_inline))
            })
            .when(show_more, |d| d.child(more_menu))
            .into_any_element()
    }

    fn build_header_menu(
        view: &Entity<Self>,
        col_idx: usize,
        mut menu: Menu,
        _window: &mut Window,
        cx: &mut Context<Menu>,
    ) -> Menu {
        let this = view.read(cx);
        let Some(page) = &this.page else {
            return menu;
        };
        let Some(col) = page.result.columns.get(col_idx) else {
            return menu;
        };
        let col_name = col.name.clone();
        let committing = this.committing;
        let is_sorted = this.sort.iter().any(|s| s.column == col_name);
        let is_pinned = this.col_prefs.pinned.iter().any(|p| p == &col_name);
        let has_custom_width = this.col_prefs.widths.contains_key(&col_name);
        let visible_count = this
            .resolve_current_columns_fallback(cx)
            .map_or(page.result.columns.len(), |r| {
                r.pinned_indices.len() + r.scroll_indices.len()
            });
        let weak = view.downgrade();

        let w_asc = weak.clone();
        let n_asc = col_name.clone();
        menu = menu.item(
            MenuItem::new(tr("Sort Ascending"))
                .icon(IconName::ArrowUp)
                .disabled(committing)
                .on_click(move |_, _, cx| {
                    w_asc
                        .update(cx, |this, cx| {
                            this.set_single_sort(&n_asc, SortDirection::Asc, cx)
                        })
                        .ok();
                }),
        );
        let w_desc = weak.clone();
        let n_desc = col_name.clone();
        menu = menu.item(
            MenuItem::new(tr("Sort Descending"))
                .icon(IconName::ArrowDown)
                .disabled(committing)
                .on_click(move |_, _, cx| {
                    w_desc
                        .update(cx, |this, cx| {
                            this.set_single_sort(&n_desc, SortDirection::Desc, cx)
                        })
                        .ok();
                }),
        );
        let w_clear = weak.clone();
        let n_clear = col_name.clone();
        menu = menu.item(
            MenuItem::new(tr("Clear Sort"))
                .disabled(!is_sorted || committing)
                .on_click(move |_, _, cx| {
                    w_clear
                        .update(cx, |this, cx| this.clear_column_sort(&n_clear, cx))
                        .ok();
                }),
        );
        menu = menu.separator();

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
                        .update(cx, |this, cx| this.toggle_column_pin(&n_pin, cx))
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
                        .update(cx, |this, cx| this.hide_column(&n_hide, cx))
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
                        .update(cx, |this, cx| this.reset_column_width(&n_reset_w, cx))
                        .ok();
                }),
        );
        menu = menu.separator();

        let w_filter = weak.clone();
        let n_filter = col_name.clone();
        menu = menu.item(
            MenuItem::new(tr("Filter by Column…"))
                .icon(IconName::Funnel)
                .on_click(move |_, window, cx| {
                    w_filter
                        .update(cx, |this, cx| {
                            this.filter_open = true;
                            this.filter_bar.update(cx, |fb, cx| {
                                fb.open_filter_for_column(n_filter.clone(), window, cx);
                            });
                        })
                        .ok();
                }),
        );
        let w_copy = weak;
        let n_copy = col_name;
        menu.item(
            MenuItem::new(tr("Copy Column Name"))
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    w_copy
                        .update(cx, |this, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(n_copy.clone()));
                            this.set_copied_status(cx);
                        })
                        .ok();
                }),
        )
    }

    fn render_grid(
        &self,
        page: &Page,
        enriched_cols: &[ColumnInfo],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let m = self.grid_metrics(cx);
        let viewport_px = self.effective_grid_viewport_px(window);
        let resolved = Rc::new(self.resolve_page_columns(page, viewport_px, m));

        let col_names: Rc<Vec<String>> = Rc::new(
            page.result
                .columns
                .iter()
                .map(|c| c.name.clone())
                .collect(),
        );
        let weak_resize = cx.entity().downgrade();
        let col_names_resize = col_names.clone();
        let on_resize: data_grid::HeaderResizeFn =
            Rc::new(move |col_idx, width_px, finished, _, cx| {
                let Some(col_name) = col_names_resize.get(col_idx).cloned() else {
                    return;
                };
                weak_resize
                    .update(cx, |this, cx| {
                        this.col_prefs.widths.insert(col_name, width_px);
                        if finished {
                            this.save_col_prefs();
                            this.sync_columns_popover(cx);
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
                    if let Some(page) = &this.page {
                        let m = this.grid_metrics(cx);
                        let w = auto_fit_column_width_with_metrics(&page.result, col_idx, m);
                        this.col_prefs.widths.insert(col_name, w);
                        this.save_col_prefs();
                        this.sync_columns_popover(cx);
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
            Self::build_header_menu(&view, col_idx, menu, window, cx)
        });
        let weak_reorder = cx.entity().downgrade();
        let col_names_reorder = col_names.clone();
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
                        this.reorder_columns(
                            &dragged_name,
                            &target_name,
                            insert_after,
                            target_in_pinned,
                            cx,
                        );
                    })
                    .ok();
            });
        let weak_sort = cx.entity().downgrade();
        let col_names_sort = col_names;
        let on_click: data_grid::HeaderClickFn = Rc::new(move |col_idx, ev, _, cx| {
            let Some(col_name) = col_names_sort.get(col_idx).cloned() else {
                return;
            };
            let shift = ev.modifiers().shift;
            weak_sort
                .update(cx, |this, cx| {
                    this.toggle_sort(&col_name, shift, cx);
                })
                .ok();
        });
        let callbacks = HeaderResizeCallbacks {
            on_resize,
            on_auto_fit,
            on_header_menu: Some(on_header_menu),
            on_reorder: Some(on_reorder),
            on_click: Some(on_click),
        };

        let make_header_cell = |c: usize, in_pinned: bool| {
            let column = enriched_cols.get(c).unwrap_or(&page.result.columns[c]);
            let ranked = self.sort.len() > 1;
            let arrow = self
                .sort
                .iter()
                .position(|s| s.column == column.name)
                .map(|i| {
                    let icon = match self.sort[i].direction {
                        SortDirection::Asc => IconName::ArrowUp,
                        SortDirection::Desc => IconName::ArrowDown,
                    };
                    (icon, ranked.then_some(i + 1))
                });
            data_grid::header_cell_interactive(
                &p,
                m,
                c,
                px(resolved.effective_widths[c]),
                column,
                arrow,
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
        let draft_count = self.staged.inserts.len();
        let total_rows = draft_count + page.result.rows.len();
        // `render_rows_for_zone` fills these during prepaint for the scrollable zone; the gutter
        // reads them at paint.
        let row_tones = self.visible_tones.clone();
        let view = cx.entity().downgrade();
        let drag_view = cx.entity().downgrade();
        let gutter = data_grid::RowNumberGutter {
            start_number: self.offset + 1,
            row_count: total_rows,
            draft_count,
            row_tone: Some(Box::new(move |i| {
                row_tones
                    .borrow()
                    .get(&i)
                    .copied()
                    .unwrap_or(data_grid::RowTone::Normal)
            })),
            on_click: Some(Box::new(move |display_index, modifiers, window, cx| {
                view.update(cx, |this, cx| {
                    this.gutter_row_clicked(display_index, modifiers, window, cx);
                })
                .ok();
            })),
            on_drag: Some(Box::new(move |display_index, window, cx| {
                drag_view
                    .update(cx, |this, cx| {
                        this.gutter_row_dragged(display_index, window, cx);
                    })
                    .ok();
            })),
        };
        let resolved_scroll = resolved.clone();
        let scroll_rows = uniform_list(
            "grid-rows",
            total_rows,
            cx.processor(move |this, range: Range<usize>, window, cx| {
                this.render_rows_for_zone(range, false, &resolved_scroll, m, window, cx)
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
                "grid-pinned-rows",
                total_rows,
                cx.processor(move |this, range: Range<usize>, window, cx| {
                    this.render_rows_for_zone(range, true, &resolved_pinned, m, window, cx)
                }),
            );
            PinnedGridZone {
                header: pinned_header,
                rows: pinned_rows,
                list_scroll: &self.pinned_list_scroll,
                width: px(resolved.pinned_total_px),
            }
        });
        let menu_view = cx.entity().downgrade();
        let body_menu: data_grid::BodyMenu = Rc::new(move |menu, window, cx| {
            let Some(view) = menu_view.upgrade() else {
                return menu;
            };
            let context_cell = view.read(cx).context_cell;
            match context_cell {
                Some((GridRow::Loaded(r), c)) => {
                    Self::loaded_cell_menu(&view, r, c, menu, window, cx)
                }
                Some((GridRow::Draft(draft_id), c)) => {
                    Self::draft_cell_menu(&view, draft_id, c, menu, window, cx)
                }
                // Outside the cells: close the empty menu and give the grid the focus that the
                // right-click would have given it without a menu.
                None => Self::dismiss_empty_menu(&view, menu, window, cx),
            }
        });
        let grid_probe = Self::width_probe(
            self.grid_viewport_width.clone(),
            cx.entity().downgrade(),
        );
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
                list_scroll: &self.list_scroll,
                h_scroll: &self.h_scroll,
                wheel: &self.wheel,
                gutter,
                body_menu: Some(body_menu),
                range_drag: Some(data_grid::RangeDrag {
                    view: cx.entity_id(),
                    pinned_cols: zone_cols(&resolved.pinned_indices),
                    scroll_cols: zone_cols(&resolved.scroll_indices),
                    on_cell: Box::new(move |display_index, col, window, cx| {
                        cell_drag_view
                            .update(cx, |this, cx| {
                                this.cell_range_dragged(display_index, col, window, cx)
                            })
                            .ok();
                    }),
                }),
            },
        )
        // Clears the cell before a cell's right-click handler sets it, so a right-click
        // outside the cells opens no menu.
        .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, _| {
            if event.button == MouseButton::Right {
                this.context_cell = None;
            }
        }))
        .key_context(TABLE_GRID)
        .track_focus(&self.grid_focus)
        .on_action(cx.listener(|this, _: &PeekReference, _, cx| this.peek_selected_cell(cx)))
        .on_action(
            cx.listener(|this, _: &ToggleInspector, window, cx| {
                this.toggle_inspector_action(window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &CommitStaged, window, cx| {
            this.handle_commit_staged(window, cx)
        }))
        .on_action(cx.listener(|this, _: &CopyGridCell, _, cx| this.copy_selected_cell(cx)))
        .on_action(cx.listener(|this, _: &FindInGrid, window, cx| this.open_find(window, cx)))
        .on_action(cx.listener(|this, _: &UndoStaged, window, cx| this.undo_staged(window, cx)))
        .on_action(cx.listener(|this, _: &SelectCellUp, window, cx| {
            this.move_selected_cell(-1, 0, false, window, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectCellDown, window, cx| {
            this.move_selected_cell(1, 0, false, window, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectCellLeft, window, cx| {
            this.move_selected_cell(0, -1, false, window, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectCellRight, window, cx| {
            this.move_selected_cell(0, 1, false, window, cx)
        }))
        .on_action(cx.listener(|this, _: &ExtendSelectionUp, window, cx| {
            this.move_selected_cell(-1, 0, true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &ExtendSelectionDown, window, cx| {
            this.move_selected_cell(1, 0, true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &ExtendSelectionLeft, window, cx| {
            this.move_selected_cell(0, -1, true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &ExtendSelectionRight, window, cx| {
            this.move_selected_cell(0, 1, true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectAllGridCells, window, cx| {
            this.select_all_cells(window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &DeleteGridRows, _, cx| this.delete_selected_rows_action(cx)),
        )
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if this.editing.is_some()
                || this.inline_picker.is_some()
                || this.confirm_delete_commit
            {
                return;
            }
            let m = &event.keystroke.modifiers;
            if event.keystroke.key == "enter"
                && !m.platform
                && !m.control
                && !m.alt
                && !m.shift
                && this.selected_cell.is_some()
            {
                this.activate_selected_cell(window, cx);
                cx.stop_propagation();
            }
        }))
        .when(self.loading, |d| d.opacity(0.6));

        div()
            .size_full()
            .relative()
            .child(grid_probe)
            .child(frame)
            .into_any_element()
    }

    /// Shown values of row `r` with staged edits already substituted.
    pub(crate) fn row_values(&self, r: usize) -> Option<Vec<Value>> {
        let page = self.page.as_ref()?;
        let row = page.result.rows.get(r)?;
        let columns = &page.result.columns;
        let pk = (!self.staged.edits.is_empty())
            .then(|| self.row_identity_for(r))
            .flatten();
        Some(
            columns
                .iter()
                .enumerate()
                .map(|(c, column)| {
                    pk.as_ref()
                        .and_then(|pk| self.staged.edits.get(pk, &column.name))
                        .unwrap_or(&row[c])
                        .clone()
                })
                .collect(),
        )
    }

    /// Shown values of row `r`: borrowed from the page when the row has no staged edit,
    /// owned with the staged edits substituted otherwise.
    fn shown_row(&self, r: usize) -> Option<Cow<'_, [Value]>> {
        let page = self.page.as_ref()?;
        let mut shown = Cow::Borrowed(page.result.rows.get(r)?.as_slice());
        let pk = (!self.staged.edits.is_empty())
            .then(|| self.row_identity_for(r))
            .flatten();
        if let Some(pk) = pk {
            for (c, column) in page.result.columns.iter().enumerate() {
                if let Some(value) = self.staged.edits.get(&pk, &column.name) {
                    shown.to_mut()[c] = value.clone();
                }
            }
        }
        Some(shown)
    }

    fn cell_trigger_info(
        &self,
        row: GridRow,
        col: usize,
        kind: RichKind,
    ) -> Option<(IconName, &'static str)> {
        if self.editing == Some((row, col)) {
            return None;
        }
        let picker_open =
            matches!(&self.inline_picker, Some(((r, c), ..)) if *r == row && *c == col);
        if picker_open {
            return None;
        }
        if matches!(kind, RichKind::Json | RichKind::Array | RichKind::Binary) {
            return Some((IconName::Maximize2, tr("Inspect cell  Space")));
        }
        if supports_inline_picker(kind) && self.cell_edit_block_reason(row, col).is_none() {
            return Some((picker_trigger_icon(kind), tr("Choose value")));
        }
        None
    }

    fn wrap_inline_picker(
        &self,
        cell_el: AnyElement,
        cell_id: usize,
        row: GridRow,
        col: usize,
        weak_self: &WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let Some(((pr, pc), ref picker, _)) = self.inline_picker else {
            return cell_el;
        };
        if (pr, pc) != (row, col) {
            return cell_el;
        }
        let w_close = weak_self.clone();
        Popover::new(("inline-picker-popover", cell_id))
            .anchor(Anchor::TopLeft)
            .open(true)
            .on_open_change(move |open, window, cx| {
                if !open {
                    w_close
                        .update(cx, |this, cx| this.close_inline_picker(window, cx))
                        .ok();
                }
            })
            .trigger(fk_peek::CellAnchor(cell_el))
            .map(|pop| popover_frame(pop, cx))
            .child(picker.clone())
            .into_any_element()
    }

    /// Closes a menu that has nothing to show and gives the grid the focus that the right-click
    /// would have given it without a menu.
    fn dismiss_empty_menu(
        view: &Entity<Self>,
        menu: Menu,
        window: &mut Window,
        cx: &mut Context<Menu>,
    ) -> Menu {
        let grid_focus = view.read(cx).grid_focus.clone();
        cx.defer_in(window, move |_, window, cx| {
            cx.emit(DismissEvent);
            grid_focus.focus(window, cx);
        });
        menu
    }

    /// Context menu of loaded cell (`r`, `c`), built from the current state when it opens.
    fn loaded_cell_menu(
        view: &Entity<Self>,
        r: usize,
        c: usize,
        mut menu: Menu,
        window: &mut Window,
        cx: &mut Context<Menu>,
    ) -> Menu {
        let this = view.read(cx);
        let Some(page) = &this.page else {
            return Self::dismiss_empty_menu(view, menu, window, cx);
        };
        let Some(shown_row) = this.shown_row(r) else {
            return Self::dismiss_empty_menu(view, menu, window, cx);
        };
        let columns = &page.result.columns;
        let Some(column) = columns.get(c) else {
            return Self::dismiss_empty_menu(view, menu, window, cx);
        };
        let grid_row = GridRow::Loaded(r);
        let can_delete = this.edit_blocked().is_none() && !this.committing;
        let can_insert = this.insert_blocked().is_none() && !this.committing;
        let selected = this.selection.contains(r);
        let target_rows: Vec<usize> = if selected
            && this.selection.is_whole_rows()
            && this.selection.len() > 1
        {
            this.selection.rows()
        } else {
            vec![r]
        };
        let can_duplicate = can_insert && target_rows.len() == 1;
        let all_targets_deleted = can_delete
            && target_rows.iter().all(|&tr| {
                this.row_identity_for(tr)
                    .is_some_and(|pk| this.staged.is_deleted(&pk))
            });
        let ref_entries: Vec<(String, FkTarget)> = match &this.referencing {
            Loadable::Ready(keys) => keys
                .iter()
                .filter_map(|key| {
                    let target = referencing_target(
                        this.engine,
                        this.access,
                        &this.key.database,
                        key,
                        columns,
                        &shown_row,
                    )?;
                    let label = format!("{} ({})", target.table, key.columns.join(", "));
                    Some((label, target))
                })
                .collect(),
            _ => Vec::new(),
        };
        let menu_targets: Vec<FkTarget> = if this.editing == Some((grid_row, c)) {
            Vec::new()
        } else {
            match &this.schema {
                Loadable::Ready(s) => keys_for_column(s, &column.name)
                    .into_iter()
                    .filter_map(|fk| {
                        fk_target(
                            this.engine,
                            this.access,
                            &this.key.database,
                            fk,
                            columns,
                            &shown_row,
                        )
                    })
                    .collect(),
                _ => Vec::new(),
            }
        };
        let col_name = column.name.clone();
        let menu_refs = ref_entries;
        let menu_rows = target_rows;
        let range_mode = this.selection.contains(r) && !this.selection.is_single_cell();
        let range_in_name = if range_mode { this.range_in_col_name(cx) } else { None };
        let weak_menu = view.downgrade();
        let has_fk = !menu_targets.is_empty() || !menu_refs.is_empty();
        for target in &menu_targets {
            let preview_target = target.clone();
            let w_preview = weak_menu.clone();
            menu = menu.item(
                MenuItem::new(trf!("Preview {table} row  {shortcut}", table = target.table, shortcut = PEEK_SHORTCUT_LABEL))
                .on_click(
                    move |_, _, cx| {
                        w_preview
                            .update(cx, |this, cx| {
                                this.open_popover(
                                    r,
                                    c,
                                    preview_target.clone(),
                                    cx,
                                )
                            })
                            .ok();
                    },
                ),
            );
            let open_target = target.clone();
            let w_open = weak_menu.clone();
            menu = menu.item(
                MenuItem::new(trf!("Open {table} in new tab", table = target.table))
                    .on_click(move |_, _, cx| {
                        w_open
                            .update(cx, |_, cx| {
                                cx.emit(OpenJump(open_target.clone()))
                            })
                            .ok();
                    }),
            );
        }
        if !menu_refs.is_empty() {
            if !menu_targets.is_empty() {
                menu = menu.separator();
            }
            let sub_refs = menu_refs.clone();
            let w_sub = weak_menu.clone();
            menu = menu.submenu(
                tr("Referenced by"),
                window,
                cx,
                move |mut sub, _, _| {
                    for (label, target) in &sub_refs {
                        let t = target.clone();
                        let w = w_sub.clone();
                        sub = sub.item(
                            MenuItem::new(label.clone()).on_click(
                                move |_, _, cx| {
                                    w.update(cx, |_, cx| {
                                        cx.emit(OpenJump(t.clone()))
                                    })
                                    .ok();
                                },
                            ),
                        );
                    }
                    sub
                },
            );
        }
        if has_fk {
            menu = menu.separator();
        }
        let w_inspect = weak_menu.clone();
        let w_detail = weak_menu.clone();
        menu = menu
            .item(MenuItem::new(tr("Inspect cell  Space")).on_click(
                move |_, window, cx| {
                    w_inspect
                        .update(cx, |this, cx| {
                            this.open_inspector(InspectorTab::Cell, false, window, cx)
                        })
                        .ok();
                },
            ))
            .item(MenuItem::new(tr("Row detail")).on_click(
                move |_, window, cx| {
                    w_detail
                        .update(cx, |this, cx| {
                            this.open_inspector(InspectorTab::Row, false, window, cx)
                        })
                        .ok();
                },
            ))
            .separator();
        let w_cell = weak_menu.clone();
        menu = menu.item(
            MenuItem::new(trf!("Copy cell  {shortcut}", shortcut = COPY_SHORTCUT_LABEL))
                .on_click(move |_, _, cx| {
                    w_cell
                        .update(cx, |this, cx| {
                            this.copy_cell(grid_row, c, cx)
                        })
                        .ok();
                }),
        );
        let copy_rows_label = if range_mode {
            tr("Copy selection as").to_string()
        } else if menu_rows.len() > 1 {
            trf!("Copy {n} rows", n = menu_rows.len())
        } else {
            tr("Copy row").to_string()
        };
        let rows_for_copy = menu_rows.clone();
        let w_copy_rows = weak_menu.clone();
        let col_for_in = col_name.clone();
        menu = menu.submenu(copy_rows_label, window, cx, move |sub, _, _| {
            full_copy_menu_entries(if range_mode {
                range_in_name.as_deref()
            } else {
                Some(&col_for_in)
            })
                .into_iter()
                .fold(sub, |sub, (label, fmt)| {
                    let w = w_copy_rows.clone();
                    let rows_vec = rows_for_copy.clone();
                    sub.item(MenuItem::new(label).on_click(
                        move |_, _, cx| {
                            w.update(cx, |this, cx| {
                                if range_mode {
                                    this.copy_loaded_range(fmt, cx)
                                } else {
                                    this.copy_loaded_rows(&rows_vec, fmt, Some(c), cx)
                                }
                            })
                            .ok();
                        },
                    ))
                })
        });
        if can_duplicate || can_delete {
            menu = menu.separator();
        }
        if can_duplicate {
            let w_dup = weak_menu.clone();
            menu = menu.item(MenuItem::new(tr("Duplicate row")).on_click(
                move |_, window, cx| {
                    w_dup
                        .update(cx, |this, cx| {
                            this.duplicate_loaded_row(r, window, cx)
                        })
                        .ok();
                },
            ));
        }
        if can_delete {
            let delete_label = match (all_targets_deleted, menu_rows.len()) {
                (true, 1) => tr("Restore row").to_string(),
                (true, n) => trf!("Restore {n} rows", n = n),
                (false, 1) => trf!("Delete row  {shortcut}", shortcut = DELETE_SHORTCUT_LABEL),
                (false, n) => {
                    trf!("Delete {n} rows  {shortcut}", n = n, shortcut = DELETE_SHORTCUT_LABEL)
                }
            };
            let w_del = weak_menu.clone();
            let rows_for_del = menu_rows.clone();
            menu = menu.item(MenuItem::new(delete_label).on_click(
                move |_, _, cx| {
                    w_del
                        .update(cx, |this, cx| {
                            this.delete_or_toggle_loaded_rows(&rows_for_del, cx)
                        })
                        .ok();
                },
            ));
        }
        menu
    }

    /// Context menu of draft cell (`draft_id`, `c`), built when it opens.
    fn draft_cell_menu(
        view: &Entity<Self>,
        draft_id: u64,
        c: usize,
        menu: Menu,
        window: &mut Window,
        cx: &mut Context<Menu>,
    ) -> Menu {
        let Some(column) = view
            .read(cx)
            .page
            .as_ref()
            .and_then(|page| page.result.columns.get(c))
        else {
            return Self::dismiss_empty_menu(view, menu, window, cx);
        };
        let grid_row = GridRow::Draft(draft_id);
        let col_name = column.name.clone();
        let weak_menu = view.downgrade();
        let w_inspect = weak_menu.clone();
        let w_detail = weak_menu.clone();
        let w_cell = weak_menu.clone();
        let w_sub = weak_menu.clone();
        let w_rem = weak_menu.clone();
        let col_for_in = col_name.clone();
        menu.item(MenuItem::new(tr("Inspect cell  Space")).on_click(
            move |_, window, cx| {
                w_inspect
                    .update(cx, |this, cx| {
                        this.open_inspector(InspectorTab::Cell, false, window, cx)
                    })
                    .ok();
            },
        ))
        .item(MenuItem::new(tr("Row detail")).on_click(
            move |_, window, cx| {
                w_detail
                    .update(cx, |this, cx| {
                        this.open_inspector(InspectorTab::Row, false, window, cx)
                    })
                    .ok();
            },
        ))
        .separator()
        .item(
            MenuItem::new(trf!("Copy cell  {shortcut}", shortcut = COPY_SHORTCUT_LABEL))
                .on_click(move |_, _, cx| {
                    w_cell
                        .update(cx, |this, cx| {
                            this.copy_cell(grid_row, c, cx)
                        })
                        .ok();
                }),
        )
        .submenu(tr("Copy row"), window, cx, move |sub, _, _| {
            full_copy_menu_entries(Some(&col_for_in))
                .into_iter()
                .fold(sub, |sub, (label, fmt)| {
                    let w = w_sub.clone();
                    sub.item(MenuItem::new(label).on_click(
                        move |_, _, cx| {
                            w.update(cx, |this, cx| {
                                this.copy_draft_row(
                                    draft_id,
                                    fmt,
                                    Some(c),
                                    cx,
                                )
                            })
                            .ok();
                        },
                    ))
                })
        })
        .separator()
        .item(
            MenuItem::new(trf!("Remove draft  {shortcut}", shortcut = DELETE_SHORTCUT_LABEL))
            .on_click(move |_, _, cx| {
                w_rem
                    .update(cx, |this, cx| this.remove_draft(draft_id, cx))
                    .ok();
            }),
        )
    }

    /// Builds only the visible rows in `range` for either the pinned-left zone (`pinned_zone`)
    /// or the horizontally scrollable zone.
    fn render_rows_for_zone(
        &mut self,
        range: Range<usize>,
        pinned_zone: bool,
        resolved: &ResolvedColumns,
        m: GridMetrics,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = palette(cx);
        let visible_tones = self.visible_tones.clone();
        if !pinned_zone {
            visible_tones.borrow_mut().clear();
        }
        let enriched_cols = self.enriched_columns_rc();
        let can_delete = self.edit_blocked().is_none() && !self.committing;
        let Some(page) = &self.page else {
            return Vec::new();
        };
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
                &self.h_scroll,
                window,
            ))
        };
        let visible_cols: &[usize] = match &span {
            None => &resolved.pinned_indices,
            Some(span) => &resolved.scroll_indices[span.range.clone()],
        };
        let first_visual_col = resolved
            .pinned_indices
            .first()
            .or_else(|| resolved.scroll_indices.first())
            .copied();
        let columns = &page.result.columns;
        let draft_count = self.staged.inserts.len();
        let schema = match &self.schema {
            Loadable::Ready(schema) => Some(schema),
            _ => None,
        };
        let mono = mono_font(cx);
        let weak_self = cx.entity().downgrade();
        // Columns tinted as in-range; none for a single cell (it only gets the border) or whole
        // rows (their row tone already marks them).
        let range_cols = if self.selection.is_single_cell() || self.selection.is_whole_rows() {
            Vec::new()
        } else {
            let visible_order: Vec<usize> = resolved
                .pinned_indices
                .iter()
                .chain(&resolved.scroll_indices)
                .copied()
                .collect();
            self.selection.columns(&visible_order)
        };
        let view_id = cx.entity_id();
        range
            .filter_map(|display_index| {
                if display_index < draft_count {
                    let draft_id = self.staged.inserts[display_index].id;
                    let cells = visible_cols.iter().copied().map(|c| {
                        let raw_col = &columns[c];
                        let column = enriched_cols.get(c).unwrap_or(raw_col);
                        let cell_id = display_index * columns.len() + c;
                        let val_opt = self.staged.draft_value(draft_id, &column.name).cloned();
                        let layout_val = val_opt.as_ref().unwrap_or(&Value::Null);
                        let kind = classify_column(column, layout_val);
                        let grid_row = GridRow::Draft(draft_id);
                        let is_selected_cell = self.selected_cell == Some((grid_row, c));
                        let trigger_info = self.cell_trigger_info(grid_row, c, kind);
                        let cell = data_grid::body_cell_with_metrics(
                            &p,
                            cell_id,
                            px(resolved.effective_widths[c]),
                            layout_val,
                            BodyCellOptions {
                                staged: false,
                                selected_cell: is_selected_cell,
                                highlight_bg: None,
                                cell_px: m.cell_px,
                                in_range: false,
                            },
                        )
                        .when(is_selected_cell && trigger_info.is_some(), |d| d.pr(px(22.)))
                        .on_click(cx.listener(
                            move |this, event: &ClickEvent, window, cx| {
                                this.draft_cell_clicked(
                                    draft_id,
                                    c,
                                    event.click_count(),
                                    window,
                                    cx,
                                )
                            },
                        ));
                        let cell = if self.editing == Some((grid_row, c)) {
                            cell.px(px(2.)).child(
                                div()
                                    .w_full()
                                    .on_action(
                                        cx.listener(|this, _: &Escape, _, cx| this.cancel_edit(cx)),
                                    )
                                    .child(Input::new(&self.edit_input).small()),
                            )
                        } else {
                            let content = match &val_opt {
                                Some(v) => data_grid::rich_cell_value(&p, kind, v, false),
                                None => data_grid::default_cell_value(&p),
                            };
                            let cell = if Some(c) == first_visual_col {
                                cell.gap_1()
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.success))
                                            .child("+"),
                                    )
                                    .child(content)
                            } else {
                                cell.child(content)
                            };
                            cell.when_some(trigger_info, |d, (icon, tip)| {
                                d.child(
                                    data_grid::cell_trigger_button(
                                        &p,
                                        cell_id,
                                        icon,
                                        tip,
                                        is_selected_cell,
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.select_draft_cell(draft_id, c, window, cx);
                                            this.activate_cell(grid_row, c, window, cx);
                                        },
                                    )),
                                )
                            })
                        };
                        let cell_el: AnyElement = cell
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, _, window, cx| {
                                    this.context_cell = Some((grid_row, c));
                                    this.select_draft_cell(draft_id, c, window, cx)
                                }),
                            )
                            .into_any_element();
                        self.wrap_inline_picker(cell_el, cell_id, grid_row, c, &weak_self, cx)
                    });
                    if !pinned_zone {
                        visible_tones
                            .borrow_mut()
                            .insert(display_index, data_grid::RowTone::Draft);
                    }
                    let row = data_grid::body_row_with_metrics(
                        &p,
                        display_index,
                        data_grid::RowTone::Draft,
                        m,
                    );
                    return Some(match &span {
                        None => row.children(cells).into_any_element(),
                        Some(span) => data_grid::spanned_row(row, span, cells).into_any_element(),
                    });
                }

                let r = display_index - draft_count;
                let row = page.result.rows.get(r)?;
                let pk = (!self.staged.edits.is_empty() || !self.staged.deletes.is_empty())
                    .then(|| self.row_identity_for(r))
                    .flatten();
                let is_deleted = pk.as_ref().is_some_and(|pk| self.staged.is_deleted(pk));
                let shown_row = self.shown_row(r)?;
                let selected = self.selection.is_whole_rows() && self.selection.contains(r);
                let tone = if is_deleted {
                    data_grid::RowTone::Deleted
                } else if selected {
                    data_grid::RowTone::Selected
                } else {
                    data_grid::RowTone::Normal
                };
                if !pinned_zone {
                    // The gutter shows a staged delete only while rows can be edited.
                    let gutter_tone = if is_deleted && !can_delete {
                        if selected {
                            data_grid::RowTone::Selected
                        } else {
                            data_grid::RowTone::Normal
                        }
                    } else {
                        tone
                    };
                    visible_tones.borrow_mut().insert(display_index, gutter_tone);
                }
                let cells = visible_cols.iter().copied().map(|c| {
                    let raw_col = &columns[c];
                    let column = enriched_cols.get(c).unwrap_or(raw_col);
                    let staged = (!is_deleted)
                        .then(|| {
                            pk.as_ref()
                                .and_then(|pk| self.staged.edits.get(pk, &column.name))
                        })
                        .flatten();
                    let value = if is_deleted { &row[c] } else { &shown_row[c] };
                    let kind = classify_column(column, value);
                    let cell_id = display_index * columns.len() + c;
                    let grid_row = GridRow::Loaded(r);
                    let cell_targets: Vec<FkTarget> = if self.editing == Some((grid_row, c)) {
                        Vec::new()
                    } else {
                        schema
                            .map(|s| {
                                keys_for_column(s, &column.name)
                                    .into_iter()
                                    .filter_map(|fk| {
                                        fk_target(
                                            self.engine,
                                            self.access,
                                            &self.key.database,
                                            fk,
                                            columns,
                                            &shown_row,
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    let jump = cell_targets.first().cloned();
                    let is_selected_cell = self.selected_cell == Some((grid_row, c));
                    let trigger_info = self.cell_trigger_info(grid_row, c, kind);
                    // Find matches win over highlight rules; the current one is the selected cell.
                    let found = self
                        .find
                        .as_ref()
                        .is_some_and(|f| f.match_set.contains(&(r, c)));
                    let highlight_bg = match found {
                        true => Some(highlight_tint(&p, HighlightColor::Amber)),
                        false => (!is_deleted)
                            .then(|| {
                                self.compiled_highlights
                                    .resolve(&enriched_cols, &shown_row, c)
                                    .map(|color| highlight_tint(&p, color))
                            })
                            .flatten(),
                    };
                    let has_fk = jump.is_some();
                    let right_pad = match (has_fk, trigger_info.is_some() && is_selected_cell) {
                        (true, true) => Some(px(38.)),
                        (true, false) | (false, true) => Some(px(22.)),
                        (false, false) => None,
                    };
                    let cell = data_grid::body_cell_with_metrics(
                        &p,
                        cell_id,
                        px(resolved.effective_widths[c]),
                        value,
                        BodyCellOptions {
                            staged: staged.is_some(),
                            selected_cell: is_selected_cell,
                            highlight_bg,
                            cell_px: m.cell_px,
                            in_range: self.selection.contains(r) && range_cols.contains(&c),
                        },
                    )
                    .when_some(right_pad, |d, pr| d.pr(pr))
                    .when(self.editing != Some((grid_row, c)), |d| {
                        let view = weak_self.clone();
                        d.on_drag(
                            data_grid::DraggedCellRange {
                                view: view_id,
                                whole_rows: false,
                            },
                            move |dragged, _, window, cx| {
                                view.update(cx, |this, cx| {
                                    this.loaded_range_drag_started(r, c, window, cx)
                                })
                                .ok();
                                cx.new(|_| dragged.clone())
                            },
                        )
                    })
                    .on_click(cx.listener(
                        move |this, event: &ClickEvent, window, cx| {
                            this.loaded_cell_clicked(
                                r,
                                c,
                                event.click_count(),
                                event.modifiers(),
                                window,
                                cx,
                            )
                        },
                    ));
                    let cell = if self.editing == Some((grid_row, c)) {
                        cell.px(px(2.)).child(
                            div()
                                .w_full()
                                .on_action(
                                    cx.listener(|this, _: &Escape, _, cx| this.cancel_edit(cx)),
                                )
                                .child(Input::new(&self.edit_input).small()),
                        )
                    } else {
                        cell.child(data_grid::rich_cell_value(&p, kind, value, staged.is_some()))
                            .when_some(trigger_info, |d, (icon, tip)| {
                                d.child(
                                    data_grid::cell_trigger_button(
                                        &p,
                                        cell_id,
                                        icon,
                                        tip,
                                        is_selected_cell,
                                        has_fk,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.select_loaded_cell(r, c, window, cx);
                                            this.activate_cell(grid_row, c, window, cx);
                                        },
                                    )),
                                )
                            })
                            .when_some(jump, |d, target| {
                                let tip = target.tooltip();
                                d.child(data_grid::fk_arrow(&p, cell_id, tip).on_click(cx.listener(
                                    move |_, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        cx.emit(OpenJump(target.clone()));
                                    },
                                )))
                            })
                    };
                    let cell_el: AnyElement = cell
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, window, cx| {
                                this.right_click_loaded_cell(r, c, window, cx)
                            }),
                        )
                        .into_any_element();
                    if let Some(((pr, pc), ref target)) = self.popover
                        && (pr, pc) == (r, c)
                    {
                        let state = self.peeks.get(POPOVER_SLOT).unwrap_or(&PeekState::Loading);
                        let w_close = weak_self.clone();
                        let w_open = weak_self.clone();
                        let open_target = target.clone();
                        Popover::new(("fk-peek-popover", cell_id))
                            .anchor(Anchor::TopLeft)
                            .open(true)
                            .on_open_change(move |open, _, cx| {
                                if !open {
                                    w_close.update(cx, |this, cx| this.close_popover(cx)).ok();
                                }
                            })
                            .trigger(fk_peek::CellAnchor(cell_el))
                            .map(|pop| popover_frame(pop, cx))
                            .child(fk_peek::peek_popover_card(
                                &p,
                                target,
                                state,
                                mono.clone(),
                                cx,
                                move |_, _, cx| {
                                    w_open
                                        .update(cx, |this, cx| {
                                            this.close_popover(cx);
                                            cx.emit(OpenJump(open_target.clone()));
                                        })
                                        .ok();
                                },
                            ))
                            .into_any_element()
                    } else {
                        self.wrap_inline_picker(cell_el, cell_id, grid_row, c, &weak_self, cx)
                    }
                });
                let row = data_grid::body_row_with_metrics(&p, r, tone, m);
                Some(match &span {
                    None => row.children(cells).into_any_element(),
                    Some(span) => data_grid::spanned_row(row, span, cells).into_any_element(),
                })
            })
            .collect()
    }

    fn render_floating_selection_bar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let rows = self.selection.rows();
        let n = rows.len();
        let in_col = self.range_in_col_name(cx).unwrap_or_else(|| "col".to_string());
        let can_delete = self.edit_blocked().is_none() && !self.committing;
        let all_deleted = can_delete
            && rows.iter().all(|&r| {
                self.editable_row_pk(r)
                    .is_some_and(|pk| self.staged.is_deleted(&pk))
            });

        let rows_del = rows.clone();
        let weak_more = cx.entity().downgrade();

        div()
            .absolute()
            .bottom_3()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .px_4()
            .child(
                div()
                    .id("floating-selection-bar")
                    .occlude()
                    .max_w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .px_3()
                    .py_1p5()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.popover_border))
                    .bg(rgb(p.popover))
                    .shadow_lg()
                    .type_role(TypeRole::Secondary)
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .child(trf!("{n} rows selected", n = n)),
                    )
                    .child(v_sep(&p))
                    .child(
                        ghost_button("sel-copy-md", tr("Copy Markdown"), None)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.copy_loaded_range(CopyFormat::Markdown, cx)
                            })),
                    )
                    .child(
                        ghost_button("sel-copy-in", trf!("Copy IN({column})", column = in_col), None)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.copy_loaded_range(CopyFormat::InList, cx)
                            })),
                    )
                    .child(
                        ghost_button("sel-copy-update", tr("Copy UPDATE"), None)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.copy_loaded_range(CopyFormat::SqlUpdate, cx)
                            })),
                    )
                    .child(
                        ghost_button("sel-copy-more", tr("More"), Some(IconName::ChevronDown))
                            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                                [
                                    (tr("Copy TSV"), CopyFormat::Tsv),
                                    (tr("Copy CSV"), CopyFormat::Csv),
                                    (tr("Copy JSON"), CopyFormat::Json),
                                    (tr("Copy XML"), CopyFormat::Xml),
                                    (tr("Copy SQL INSERT"), CopyFormat::SqlInsert),
                                ]
                                .into_iter()
                                .fold(menu, |menu, (label, fmt)| {
                                    let w = weak_more.clone();
                                    menu.item(MenuItem::new(label).on_click(
                                        move |_, _, cx| {
                                            w.update(cx, |this, cx| {
                                                this.copy_loaded_range(fmt, cx)
                                            })
                                            .ok();
                                        },
                                    ))
                                })
                            }),
                    )
                    .when(can_delete, |d| {
                        let btn = if all_deleted {
                            ghost_button("sel-restore-rows", tr("Restore"), None)
                        } else {
                            danger_button("sel-delete-rows", tr("Delete"), Some(IconName::Trash))
                        };
                        d.child(v_sep(&p)).child(btn.on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.delete_or_toggle_loaded_rows(&rows_del, cx)
                            },
                        )))
                    })
                    .child(
                        icon_button("sel-clear", IconName::Close, tr("Clear selection"))
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.selection.clear();
                                this.selected_cell = None;
                                this.clear_peeks();
                                this.sync_inspector(window, cx);
                                this.grid_focus.focus(window, cx);
                                cx.notify();
                            })),
                    ),
            )
    }

    /// Renders the delete-commit confirmation modal for hoisting at `Shell::render` root.
    pub fn render_delete_commit_dialog(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.confirm_delete_commit {
            return None;
        }
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, self.committing, false);
        let deletes = self.staged.delete_count();
        let total = self.staged.len();
        let sql_lines =
            self.staged
                .preview_sql_with_limit(self.engine, &self.object, self.uses_limit_one());
        let (title, confirm_label) = if deletes == 1 {
            (tr("Commit 1 delete?").to_string(), tr("Commit (1 delete)").to_string())
        } else {
            (
                trf!("Commit {n} deletes?", n = deletes),
                trf!("Commit ({n} deletes)", n = deletes),
            )
        };

        let header_extra = div()
            .min_w_0()
            .truncate()
            .font_family(mono_font(cx))
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .child(format!(
                "{} · {}",
                self.object,
                if total == 1 {
                    tr("1 staged change").to_string()
                } else {
                    trf!("{n} staged changes", n = total)
                }
            ))
            .into_any_element();

        let body = div()
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .px_3()
                    .py_2()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(composite(p.danger, 0.40, p.popover)))
                    .bg(rgb(composite(p.danger, 0.10, p.popover)))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(
                        tr("This commit permanently deletes row(s) from the table. Review the SQL statements below before committing."),
                    ),
            )
            .child(
                div()
                    .id("delete-commit-sql-preview")
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .overflow_x_scroll()
                    .p_2p5()
                    .corner_md()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .font_family(mono_font(cx))
                    .text_size(px(mono_font_size(cx)))
                    .text_color(rgb(p.text))
                    .children(
                        sql_lines
                            .into_iter()
                            .map(|line| div().whitespace_nowrap().child(line)),
                    ),
            );

        let weak_close = entity.downgrade();
        let weak_cancel = entity.downgrade();
        let weak_confirm = entity.downgrade();

        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost_button("delete-commit-cancel", tr("Cancel"), None)
                    .size(ButtonSize::Dialog)
                    .disabled(self.committing)
                    .track_focus(&self.confirm_cancel_focus)
                    .on_click(move |_, window, cx| {
                        weak_cancel
                            .update(cx, |this, cx| this.cancel_delete_commit(window, cx))
                            .ok();
                    }),
            )
            .child(
                danger_button("delete-commit-confirm", confirm_label, None)
                    .size(ButtonSize::Dialog)
                    .disabled(self.committing)
                    .on_click(move |_, _, cx| {
                        weak_confirm
                            .update(cx, |this, cx| {
                                this.set_confirm_delete_commit(false, cx);
                                this.commit(cx);
                            })
                            .ok();
                    }),
            );

        Some(
            modal_shell(
                "delete-commit-dialog",
                size,
                window.viewport_size(),
                policy,
                allow_esc,
                move |window, cx| {
                    if allow_esc {
                        weak_close
                            .update(cx, |this, cx| this.cancel_delete_commit(window, cx))
                            .ok();
                    }
                },
                title,
                Some(header_extra),
                body,
                None,
                footer_right,
                cx,
            )
            .on_action(|_: &CommitStaged, _, _| {})
            .focus_trap("delete-commit-dialog-trap", &self.confirm_trap_focus)
            .into_any_element(),
        )
    }

    /// Edit hint and parse error while a cell is being edited, or why a double-clicked
    /// cell cannot be edited.
    fn render_edit_strip(&self, p: &Palette) -> Option<Div> {
        if let Some(hint) = self.edit_hint {
            return Some(
                div()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.warning))
                    .child(hint),
            );
        }
        let (_, col) = self.editing?;
        let column = self.page.as_ref()?.result.columns.get(col)?.name.clone();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .border_t_1()
                .border_color(rgb(p.border))
                .type_role(TypeRole::Secondary)
                .child(
                    div()
                        .text_color(rgb(p.muted))
                        .child(trf!("Editing {column} — Enter stages, Esc cancels", column = column)),
                )
                .when_some(self.edit_error.clone(), |d, err| {
                    d.child(div().text_color(rgb(p.danger)).child(err))
                }),
        )
    }

    fn selection_stats(&self, cx: &App) -> Option<SelectionStats> {
        let page = self.page.as_ref()?;
        let fallback_col = self.resolve_current_columns_fallback(cx).and_then(|resolved| {
            resolved
                .pinned_indices
                .into_iter()
                .chain(resolved.scroll_indices)
                .next()
        });
        compute_table_selection_stats(
            &page.result,
            &self.staged,
            |r| self.row_identity_for(r),
            &self.selection,
            self.selected_cell.map(|(_, c)| c),
            fallback_col,
        )
    }

    /// The pane header's dim line: `{schema} · {N} rows`, with whichever part is known.
    pub fn header_subtitle(&self) -> Option<String> {
        let schema = split_object_ref(self.engine, &self.object).0;
        let rows = self
            .page
            .as_ref()
            .and_then(|p| p.result.total_count)
            .map(|n| trf!("{n} rows", n = thousands(n)));
        match (schema, rows) {
            (Some(schema), Some(rows)) => Some(format!("{schema} · {rows}")),
            (Some(schema), None) => Some(schema.to_string()),
            (None, rows) => rows,
        }
    }

    /// Why editing is off, or the keyless-row notice; shown in the footer (it was in the toolbar).
    fn edit_notice(&self, p: &Palette) -> Option<AnyElement> {
        if let Some(reason) = self.edit_blocked() {
            return Some(
                div()
                    .id("table-edit-blocked")
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(p.warning))
                    .tooltip(move |window, cx| {
                        tooltip_sized(Tooltip::new(trf!("Editing disabled: {reason}", reason = reason)))
                            .build(window, cx)
                    })
                    .child(trf!("Editing disabled: {reason}", reason = reason))
                    .into_any_element(),
            );
        }
        let mode = self.row_identity_mode()?;
        let notice = row_identity_notice(&mode)?;
        let tip = row_identity_tooltip(&mode).unwrap_or_else(|| notice.clone());
        Some(
            div()
                .id("table-keyless-identity-notice")
                .min_w_0()
                .truncate()
                .tooltip(move |window, cx| {
                    tooltip_sized(Tooltip::new(tip.clone())).build(window, cx)
                })
                .child(notice)
                .into_any_element(),
        )
    }

    /// `rows X–Y of N · C cols · ms`, page-size dropdown (`100 / 500 / 1,000`), direct page jump,
    /// Quick Stats pill (when 2+ rows selected), the outcome of the last commit, and `N staged edits`
    /// with Preview SQL / Discard / Commit.
    fn render_bottom_bar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let footer_w = self.effective_grid_viewport_px(window);
        let stats = self.selection_stats(cx);
        let n = self.staged.len();
        let shown = self.page.as_ref().map_or(0, |p| p.result.rows.len());
        let total = self.page.as_ref().and_then(|p| p.result.total_count);
        let page_size_n = self.page_size.as_usize();
        let has_prev = self.offset > 0;
        let has_next = self.page.is_some()
            && match total {
                Some(total) => self.offset + (shown as u64) < total,
                None => shown >= page_size_n,
            };
        let offset = self.offset;
        let pages_total = total_pages(total, page_size_n);
        let label = match &self.page {
            _ if self.loading => tr("Loading…").to_string(),
            Some(page) => {
                let cols = match page.result.columns.len() {
                    1 => tr("1 col").to_string(),
                    n => trf!("{n} cols", n = n),
                };
                format!(
                    "{} · {cols} · {} ms",
                    page_label(offset, shown, total),
                    page.result.execution_time_ms
                )
            }
            None => String::new(),
        };
        let weak_page_size = cx.entity().downgrade();
        let cur_page_size = self.page_size;
        let page_size_btn = ghost_button(
            "table-page-size",
            trf!("{n} / page", n = page_size_label(cur_page_size)),
            Some(IconName::ChevronDown),
        )
        .size(ButtonSize::Compact)
        .flex_none()
        .disabled(self.loading || self.committing)
        .tooltip(tr("Rows per page"))
        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
            PageSize::ALL.into_iter().fold(menu, |menu, ps| {
                let w = weak_page_size.clone();
                menu.item(
                    MenuItem::new(trf!("{n} rows", n = page_size_label(ps)))
                        .checked(ps == cur_page_size)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| this.set_page_size(ps, cx)).ok();
                        }),
                )
            })
        });
        let preview = (self.show_preview && n > 0).then(|| {
            div()
                .id("staged-preview")
                .max_h(px(160.))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(rgb(p.border))
                .font_family(mono_font(cx))
                .text_size(px(mono_font_size(cx)))
                .children(
                    self.staged
                        .preview_sql_with_limit(self.engine, &self.object, self.uses_limit_one())
                        .into_iter()
                        .map(|line| div().whitespace_nowrap().child(line)),
                )
        });
        let bar = pane_footer_frame(&p)
            .overflow_hidden()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.text))
                    .child(label),
            )
            .child(page_size_btn)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        icon_button("page-prev", IconName::ChevronLeft, tr("Previous page"))
                            .size(ButtonSize::IconSm)
                            .flex_none()
                            .disabled(!has_prev || self.loading || self.committing)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.go_to_offset(offset.saturating_sub(page_size_n as u64), cx)
                            })),
                    )
                    .child(
                        div()
                            .w(ui_rem(46.))
                            .font_family(mono_font(cx))
                            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                                this.page_input_dirty = true;
                                this.grid_focus.focus(window, cx);
                                cx.notify();
                            }))
                            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                                this.page_input_dirty = true;
                                this.grid_focus.focus(window, cx);
                                cx.notify();
                            }))
                            .child(Input::new(&self.page_input).small()),
                    )
                    .when_some(pages_total, |d, total_p| {
                        d.child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .child(format!("/ {total_p}")),
                        )
                    })
                    .child(
                        icon_button("page-next", IconName::ChevronRight, tr("Next page"))
                            .size(ButtonSize::IconSm)
                            .flex_none()
                            .disabled(!has_next || self.loading || self.committing)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.go_to_offset(offset + shown as u64, cx)
                            })),
                    ),
            )
            .when_some(stats, |d, stats| {
                let weak_stats = cx.entity().downgrade();
                d.child(quick_stats_pill(
                    "table-quick-stats",
                    &stats,
                    footer_w,
                    &p,
                    mono_font(cx),
                    move |_, cx| {
                        weak_stats
                            .update(cx, |this, cx| this.set_copied_status(cx))
                            .ok();
                    },
                ))
            })
            .children(self.edit_notice(&p))
            .child(div().flex().flex_1().min_w_0().justify_end().when_some(
                self.commit_status.clone(),
                |d, status| {
                    let (text, color) = match status {
                        CommitStatus::Done(text) => (text, p.muted),
                        CommitStatus::Warning(text) => (text, p.warning),
                        CommitStatus::Failed(text) => (text, p.danger),
                    };
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(color))
                            .child(text),
                    )
                },
            ))
            .when(n > 0 || self.committing, |d| {
                d.child(if self.committing {
                    div().flex_none().child(tr("Committing…"))
                } else {
                    div()
                        .flex_none()
                        .text_color(rgb(p.staged_text))
                        .child(self.staged.summary_label())
                })
                .child(
                    ghost_button("staged-preview-toggle", tr("Preview SQL"), None)
                        .size(ButtonSize::Compact)
                        .flex_none()
                        .selected(self.show_preview)
                        .disabled(self.committing)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.show_preview = !this.show_preview;
                            cx.notify();
                        })),
                )
                .child(
                    ghost_button("staged-discard", tr("Discard"), None)
                        .size(ButtonSize::Compact)
                        .flex_none()
                        .disabled(self.committing)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.discard(cx))),
                )
            });
        div()
            .flex()
            .flex_none()
            .flex_col()
            .children(preview)
            .child(bar)
    }

    fn render_data(
        &self,
        enriched_cols: &[ColumnInfo],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = palette(cx);
        let body = match &self.page {
            Some(page) if page.result.columns.is_empty() => {
                empty_state(&p, tr("No columns")).into_any_element()
            }
            Some(page) => div()
                .size_full()
                .relative()
                .child(self.render_grid(page, enriched_cols, window, cx))
                .when(self.selection.is_whole_rows() && self.selection.len() >= 2, |d| {
                    d.child(self.render_floating_selection_bar(cx))
                })
                .into_any_element(),
            None if self.loading => empty_state(&p, tr("Loading rows…")).into_any_element(),
            None => div().into_any_element(),
        };
        // Cached, the bar is laid out from this style alone; an error line makes its height
        // depend on the text, so then it renders as a plain child.
        let filter_bar = match self.filter_bar.read(cx).fixed_height() {
            Some(height) => self
                .filter_bar
                .clone()
                .cached(StyleRefinement::default().w_full().flex_none().h(height))
                .into_any_element(),
            None => self.filter_bar.clone().into_any_element(),
        };
        let toast = self.export.render_toast(cx);
        let strip = self.export.render_strip(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &CommitStaged, window, cx| {
                this.handle_commit_staged(window, cx)
            }))
            .when(self.filter_open || self.filter_applied(), |d| d.child(filter_bar))
            .children(self.render_find_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(body)
                    .children(toast),
            )
            .children(self.render_edit_strip(&p))
            .children(strip)
            .child(self.render_bottom_bar(window, cx))
    }

    fn ensure_structure_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.structure.is_some() {
            return;
        }
        let Loadable::Ready(object) = &self.schema else {
            return;
        };
        let schema = object.clone();
        let key = self.key.clone();
        let connection_name = self.connection_name.clone();
        let engine = self.engine;
        let access = self.access;
        let available_tables = self.available_tables.clone();
        let runtime = self.runtime.clone();
        let manager = self.manager.clone();
        let history = self.history.clone();
        let editor = cx.new(|cx| {
            StructureEditor::new_alter(
                key,
                connection_name,
                engine,
                access,
                schema,
                available_tables,
                runtime,
                manager,
                history,
                window,
                cx,
            )
        });
        let sub = cx.subscribe(&editor, |this, _, event: &StructureEvent, cx| match event {
            StructureEvent::SchemaCommitted { object } => {
                this.load_schema(cx);
                if !this.inspector_only {
                    this.load_page(cx);
                }
                cx.emit(TableSchemaChanged {
                    object: object.clone(),
                });
            }
            StructureEvent::OpenQueryRequested { sql } => {
                cx.emit(OpenQueryFromStructure { sql: sql.clone() });
            }
            StructureEvent::DirtyChanged(dirty) => {
                if *dirty != this.schema_dirty {
                    this.schema_dirty = *dirty;
                    cx.emit(SchemaDirtyChanged);
                }
                cx.notify();
            }
            StructureEvent::TableCreated { .. } => {}
        });
        self.structure = Some((editor, sub));
    }

    fn render_structure(&self, cx: &App) -> AnyElement {
        let p = palette(cx);
        if let Some((editor, _)) = &self.structure {
            return editor.clone().into_any_element();
        }
        match &self.schema {
            Loadable::Loading | Loadable::Ready(_) => {
                empty_state(&p, tr("Loading structure…")).into_any_element()
            }
            Loadable::Failed(err) => error_line(&p, err.to_string()).into_any_element(),
        }
    }
}

impl Render for TableView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_structure_editor(window, cx);
        let offsets = self.scroll_offsets();
        if self.popover.is_some() && self.popover_scroll != Some(offsets) {
            self.popover = None;
            self.popover_scroll = None;
            self.peeks.close(POPOVER_SLOT);
            if let Some(job) = self.peek_tasks.remove(&POPOVER_SLOT) {
                job.abort();
            }
            self.grid_focus.focus(window, cx);
        }
        if self.inline_picker.is_some() && self.inline_picker_scroll != Some(offsets) {
            self.inline_picker = None;
            self.inline_picker_scroll = None;
            self.grid_focus.focus(window, cx);
        }
        if self.page_input_dirty {
            self.page_input_dirty = false;
            let page_str = self.current_page_number().to_string();
            self.page_input
                .update(cx, |s, cx| s.set_value(page_str, window, cx));
        }
        if self.inspector_open && self.inspector_dirty {
            self.sync_inspector_if_needed(window, cx);
        }
        if self.pending_export && self.can_export() {
            self.pending_export = false;
            let weak = cx.entity().downgrade();
            window.on_next_frame(move |window, cx| {
                weak.update(cx, |tv, cx| {
                    if tv.can_export() {
                        tv.open_export(window, cx);
                    }
                })
                .ok();
            });
        }
        let p = palette(cx);
        let body = match self.mode {
            Mode::Data => {
                let enriched_cols = self.enriched_columns_rc();
                self.render_data(&enriched_cols, window, cx)
                    .into_any_element()
            }
            // A running export's strip and its toast stay in reach here too.
            Mode::Structure => {
                let toast = self.export.render_toast(cx);
                let strip = self.export.render_strip(cx);
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .relative()
                            .child(self.render_structure(cx))
                            .children(toast),
                    )
                    .children(strip)
                    .into_any_element()
            }
        };
        div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .on_action(
                cx.listener(|this, _: &CloseOverlay, window, cx| this.handle_escape(window, cx)),
            )
            .child(div().flex_1().min_h_0().min_w_0().child(body))
    }
}

fn page_size_label(size: PageSize) -> &'static str {
    match size {
        PageSize::P100 => "100",
        PageSize::P500 => "500",
        PageSize::P1000 => "1,000",
    }
}

fn picker_trigger_icon(kind: RichKind) -> IconName {
    match kind {
        RichKind::Date => IconName::Calendar,
        RichKind::Time | RichKind::Timestamp => IconName::Clock,
        _ => IconName::ChevronDown,
    }
}

fn full_copy_menu_entries(in_col: Option<&str>) -> [(String, CopyFormat); 8] {
    let in_label = match in_col {
        Some(col) => format!("IN ({col})"),
        None => "IN (… )".to_string(),
    };
    [
        ("TSV".to_string(), CopyFormat::Tsv),
        ("CSV".to_string(), CopyFormat::Csv),
        ("JSON".to_string(), CopyFormat::Json),
        ("Markdown".to_string(), CopyFormat::Markdown),
        ("XML".to_string(), CopyFormat::Xml),
        (in_label, CopyFormat::InList),
        ("SQL INSERT".to_string(), CopyFormat::SqlInsert),
        ("SQL UPDATE".to_string(), CopyFormat::SqlUpdate),
    ]
}

fn v_sep(p: &Palette) -> Div {
    div().w(px(1.)).h(px(16.)).bg(rgb(p.border)).flex_none()
}

fn error_line(p: &Palette, text: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_1()
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.danger))
        .child(text.into())
}

fn loaded_cell_edit_block_reason(
    edit_blocked: Option<&'static str>,
    pk_present: bool,
    is_deleted: bool,
    enriched: &ColumnInfo,
    schema_columns: &[ColumnInfo],
    identity_mode: Option<&RowIdentityMode>,
) -> Option<&'static str> {
    if let Some(reason) = edit_blocked {
        return Some(reason);
    }
    if !pk_present {
        return Some(tr("Row identity is missing"));
    }
    if is_deleted {
        return Some(tr("Restore row before editing"));
    }
    let key_locked = match identity_mode {
        Some(mode) => !column_editable_for_mode(schema_columns, mode, &enriched.name),
        None => enriched.is_primary_key || !column_editable(schema_columns, &enriched.name),
    };
    if key_locked {
        return Some(
            if matches!(identity_mode, Some(RowIdentityMode::UniqueIndex { .. })) {
                tr("Unique key columns are read-only")
            } else {
                tr("Primary key columns are read-only")
            },
        );
    }
    if enriched.is_generated {
        return Some(tr("Generated columns are read-only"));
    }
    None
}

enum PendingInlineEdit<'a> {
    Draft {
        draft_id: u64,
        col_name: String,
        data_type: &'a str,
        text: &'a str,
    },
    Loaded {
        pk: Vec<(String, Value)>,
        col_name: String,
        original: &'a Value,
        text: &'a str,
    },
}

fn apply_inline_edit_to_staged(
    staged: &mut StagedChanges,
    edit: PendingInlineEdit<'_>,
) -> Result<(), String> {
    match edit {
        PendingInlineEdit::Draft {
            draft_id,
            col_name,
            data_type,
            text,
        } => {
            let value = parse_new_cell_input(data_type, text)?;
            staged.set_draft_value(draft_id, col_name, value);
            Ok(())
        }
        PendingInlineEdit::Loaded {
            pk,
            col_name,
            original,
            text,
        } => {
            let value = parse_cell_input(original, text)?;
            staged
                .edits
                .stage_against_original(pk, col_name, value, original);
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitPlan {
    Nothing,
    Blocked,
    ConfirmDeletes,
    CommitNow,
}

fn plan_commit_staged(
    committing: bool,
    staged: &StagedChanges,
    edit_blocked: Option<&'static str>,
    insert_blocked: Option<&'static str>,
) -> CommitPlan {
    if committing || staged.is_empty() {
        return CommitPlan::Nothing;
    }
    let needs_edit_perm = !staged.deletes.is_empty() || !staged.edits.is_empty();
    let needs_insert_perm = !staged.inserts.is_empty();
    if (needs_edit_perm && edit_blocked.is_some())
        || (needs_insert_perm && insert_blocked.is_some())
    {
        return CommitPlan::Blocked;
    }
    if staged.delete_count() > 0 {
        CommitPlan::ConfirmDeletes
    } else {
        CommitPlan::CommitNow
    }
}

fn should_clear_inline_col(
    col_idx: usize,
    columns: Option<&[ColumnInfo]>,
    hidden: &[String],
    clear_all: bool,
) -> bool {
    if clear_all {
        return true;
    }
    let Some(columns) = columns else {
        return true;
    };
    columns
        .get(col_idx)
        .is_none_or(|c| hidden.iter().any(|h| h == &c.name))
}

fn effective_cell_value<'a>(
    result: &'a QueryResult,
    staged: &'a StagedChanges,
    pk: Option<&[(String, Value)]>,
    row: usize,
    col: usize,
) -> Option<&'a Value> {
    let column = result.columns.get(col)?;
    let raw = result.rows.get(row)?.get(col)?;
    let is_deleted = pk.is_some_and(|pk| staged.is_deleted(pk));
    if is_deleted {
        return Some(raw);
    }
    Some(
        pk.and_then(|pk| staged.edits.get(pk, &column.name))
            .unwrap_or(raw),
    )
}

fn compute_table_selection_stats(
    result: &QueryResult,
    staged: &StagedChanges,
    row_pk: impl Fn(usize) -> Option<Vec<(String, Value)>>,
    selection: &GridSelection,
    selected_col: Option<usize>,
    fallback_col: Option<usize>,
) -> Option<SelectionStats> {
    if selection.len() < 2 || result.columns.is_empty() {
        return None;
    }
    let col_idx = selection_col_index(result.columns.len(), selected_col, fallback_col)?;
    let col_name = &result.columns[col_idx].name;
    let pks: Vec<Option<Vec<(String, Value)>>> = if staged.edits.is_empty() && staged.deletes.is_empty()
    {
        Vec::new()
    } else {
        selection.rows().into_iter().map(row_pk).collect()
    };
    let values: Vec<&Value> = selection
        .rows()
        .into_iter()
        .enumerate()
        .filter_map(|(idx, r)| {
            let pk = pks.get(idx).and_then(|p| p.as_deref());
            effective_cell_value(result, staged, pk, r, col_idx)
        })
        .collect();
    compute_selection_stats(col_name, values)
}

/// Whether Commit fits inline in a table pane `pane_px` wide (the header keeps ~220px for its
/// icon, title and close button; Columns and `⋯` take 28px each, with 6px gaps).
fn table_commit_inline(pane_px: f32, commit_px: f32) -> bool {
    pane_px - 220.0 >= commit_px + 28.0 + 28.0 + 12.0
}

fn width_probe_changed(prev: Pixels, next: Pixels) -> bool {
    next > px(0.) && (f32::from(next) - f32::from(prev)).abs() > 0.5
}

#[cfg(test)]
mod tests {
    use gpui_kit::px;
    use manta_app::row_ops::StagedChanges;
    use manta_core::driver::{ColumnInfo, Value};

    use super::{
        CommitPlan, PendingInlineEdit, apply_inline_edit_to_staged, loaded_cell_edit_block_reason,
        plan_commit_staged, should_clear_inline_col, table_commit_inline, width_probe_changed,
    };

    fn col(name: &str, pk: bool, generated: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: "text".into(),
            nullable: !pk,
            is_primary_key: pk,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: generated,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    #[test]
    fn loaded_cell_edit_block_reason_rejects_missing_row_pk() {
        use manta_app::grid::RowIdentityMode;

        let id = col("id", true, false);
        let note = col("note", false, false);
        let total = col("total", false, true);
        let schema = vec![id.clone(), note.clone(), total.clone()];
        let pk_mode = RowIdentityMode::PrimaryKey(vec!["id".into()]);

        assert_eq!(
            loaded_cell_edit_block_reason(None, false, false, &note, &schema, Some(&pk_mode)),
            Some("Row identity is missing")
        );
        assert_eq!(
            loaded_cell_edit_block_reason(
                Some("The connection is read-only"),
                false,
                false,
                &note,
                &schema,
                Some(&pk_mode),
            ),
            Some("The connection is read-only")
        );
        assert_eq!(
            loaded_cell_edit_block_reason(None, true, true, &note, &schema, Some(&pk_mode)),
            Some("Restore row before editing")
        );
        assert_eq!(
            loaded_cell_edit_block_reason(None, true, false, &id, &schema, Some(&pk_mode)),
            Some("Primary key columns are read-only")
        );
        assert_eq!(
            loaded_cell_edit_block_reason(None, true, false, &total, &schema, Some(&pk_mode)),
            Some("Generated columns are read-only")
        );
        assert_eq!(
            loaded_cell_edit_block_reason(None, true, false, &note, &schema, Some(&pk_mode)),
            None
        );

        // UniqueIndex locks unique key column; SqliteRowId allows all non-generated columns.
        let slug = col("slug", false, false);
        let keyless_schema = vec![slug.clone(), note.clone()];
        let uniq_mode = RowIdentityMode::UniqueIndex {
            name: "idx_slug".into(),
            columns: vec!["slug".into()],
        };
        assert_eq!(
            loaded_cell_edit_block_reason(
                None,
                true,
                false,
                &slug,
                &keyless_schema,
                Some(&uniq_mode)
            ),
            Some("Unique key columns are read-only")
        );
        assert_eq!(
            loaded_cell_edit_block_reason(
                None,
                true,
                false,
                &note,
                &keyless_schema,
                Some(&uniq_mode)
            ),
            None
        );
        assert_eq!(
            loaded_cell_edit_block_reason(
                None,
                true,
                false,
                &slug,
                &keyless_schema,
                Some(&RowIdentityMode::SqliteRowId)
            ),
            None
        );
    }

    #[test]
    fn commit_plan_flushes_valid_inline_edit_and_aborts_on_parse_error() {
        let mut staged = StagedChanges::default();
        assert_eq!(
            plan_commit_staged(false, &staged, None, None),
            CommitPlan::Nothing
        );

        // Flushing an active inline edit stages it before planning commit (even when staged was empty)
        let pk = vec![("id".to_string(), Value::Int(1))];
        apply_inline_edit_to_staged(
            &mut staged,
            PendingInlineEdit::Loaded {
                pk: pk.clone(),
                col_name: "qty".into(),
                original: &Value::Int(10),
                text: "42",
            },
        )
        .unwrap();
        assert_eq!(staged.edits.get(&pk, "qty"), Some(&Value::Int(42)));
        assert_eq!(
            plan_commit_staged(false, &staged, None, None),
            CommitPlan::CommitNow
        );

        // Invalid active edit leaves staged unchanged and surfaces an error to abort commit
        let err = apply_inline_edit_to_staged(
            &mut staged,
            PendingInlineEdit::Loaded {
                pk: pk.clone(),
                col_name: "qty".into(),
                original: &Value::Int(10),
                text: "not_a_number",
            },
        );
        assert!(err.is_err());
        assert_eq!(staged.edits.get(&pk, "qty"), Some(&Value::Int(42)));

        // Delete present -> ConfirmDeletes
        staged.mark_deleted(pk);
        assert_eq!(
            plan_commit_staged(false, &staged, None, None),
            CommitPlan::ConfirmDeletes
        );
        assert_eq!(
            plan_commit_staged(false, &staged, Some("Read-only"), None),
            CommitPlan::Blocked
        );
    }

    #[test]
    fn commit_folds_into_overflow_below_its_threshold() {
        // 80 + 28 + 28 + 12 = 148, plus 220 reserved.
        assert!(table_commit_inline(368.0, 80.0));
        assert!(!table_commit_inline(367.0, 80.0));
        assert!(table_commit_inline(458.0, 170.0));
        assert!(!table_commit_inline(457.0, 170.0));
        assert!(!table_commit_inline(140.0, 80.0));
    }

    #[test]
    fn width_probe_changed_triggers_only_above_half_pixel_threshold() {
        assert!(!width_probe_changed(px(0.), px(0.)));
        assert!(!width_probe_changed(px(800.), px(0.)));
        assert!(width_probe_changed(px(0.), px(640.)));
        assert!(!width_probe_changed(px(640.), px(640.5)));
        assert!(!width_probe_changed(px(640.5), px(640.)));
        assert!(width_probe_changed(px(640.), px(640.6)));
        assert!(width_probe_changed(px(900.), px(620.)));
    }

    #[test]
    fn should_clear_inline_col_clears_hidden_or_reset_columns_only() {
        let cols = vec![
            col("id", true, false),
            col("status", false, false),
            col("notes", false, false),
        ];
        let hidden = vec!["notes".to_string()];

        assert!(!should_clear_inline_col(1, Some(&cols), &hidden, false));
        assert!(should_clear_inline_col(2, Some(&cols), &hidden, false));
        assert!(should_clear_inline_col(1, Some(&cols), &[], true));
        assert!(should_clear_inline_col(5, Some(&cols), &[], false));
        assert!(should_clear_inline_col(0, None, &[], false));
    }

    #[test]
    fn table_selection_stats_incorporates_staged_edits() {
        use manta_app::grid::{NumericStats, SelectionStats, SelectionStatsKind};
        use manta_app::row_ops::GridSelection;
        use manta_core::driver::QueryResult;

        let result = QueryResult {
            columns: vec![col("id", true, false), col("amount", false, false)],
            rows: vec![
                vec![Value::Int(1), Value::Int(10)],
                vec![Value::Int(2), Value::Int(20)],
                vec![Value::Int(3), Value::Int(30)],
            ],
            ..Default::default()
        };
        let mut staged = StagedChanges::default();
        let pk2 = vec![("id".to_string(), Value::Int(2))];
        staged.edits.stage(pk2, "amount", Value::Int(50));

        let mut selection = GridSelection::default();
        selection.select_cell(0, 1);
        selection.extend_to(2, 1);

        let stats = super::compute_table_selection_stats(
            &result,
            &staged,
            |r| Some(vec![("id".to_string(), result.rows[r][0].clone())]),
            &selection,
            Some(1),
            Some(0),
        );
        assert_eq!(
            stats,
            Some(SelectionStats {
                column: "amount".into(),
                kind: SelectionStatsKind::Numeric(NumericStats {
                    count: 3,
                    non_null: 3,
                    null_count: 0,
                    sum: 90.0,
                    avg: 30.0,
                    min: 10.0,
                    max: 50.0,
                }),
            })
        );
    }
}
