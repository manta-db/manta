//! A Table tab: the paged, virtualized data grid (sortable headers, WHERE bar, row detail,
//! inline edits staged until committed) and a Structure view powered by [`StructureEditor`].
//! A Schema tab hosts [`StructureEditor`] alone. All driver calls run on the tokio runtime.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Disableable as _, Selectable as _};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable};
use manta_app::export::dialog::ExportOrigin;
use manta_app::fk_nav::{
    FkTarget, PeekSet, PeekState, fk_target, keys_for_column, referencing_target,
};
use manta_app::form::engine_label;
use manta_app::grid::{
    PAGE_SIZE, check_filter, column_editable, edit_block_reason, edit_text, has_next_page,
    insert_block_reason, next_sort, page_label, parse_cell_input, row_pk, scroll_x_to_reveal,
    split_object_ref, unmatched_edits_warning,
};
use manta_app::grid_copy::{CopyFormat, format_cell, format_draft_row, format_rows};
use manta_app::row_ops::{RowSelection, StagedChanges, parse_new_cell_input};
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{
    access_pill, danger_button, ghost_button, icon_button, primary_button,
};
use manta_app::ui::shortcuts::{
    COPY_SHORTCUT_LABEL, CloseOverlay, CopyGridCell, DELETE_SHORTCUT_LABEL, DeleteGridRows,
    PEEK_SHORTCUT_LABEL, PeekReference, SelectCellDown, SelectCellLeft, SelectCellRight,
    SelectCellUp, TABLE_GRID,
};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::Palette;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{
    DriverProvider as _, ObjectSchema, PageRequest, QueryResult, ReferencingKey, SortDirection,
    SortSpec, Value,
};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::{AbortHandle, JoinHandle};

use crate::Services;
use crate::run_history::RunHistory;
use crate::views::data_grid::{self, column_widths};
use crate::views::export_controller::{ExportController, ExportSource};
use crate::views::fk_peek;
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
    widths: Vec<Pixels>,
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
    sort: Option<SortSpec>,
    /// The WHERE filter of the shown page (already accepted by the policy check).
    filter: Option<String>,
    filter_input: Entity<InputState>,
    filter_error: Option<String>,
    /// Multi-row selection of 0-based loaded page rows.
    selection: RowSelection,
    /// Selected draft row id (mutually exclusive with loaded-row `selection`).
    selected_draft: Option<u64>,
    selected_cell: Option<(GridRow, usize)>,
    /// Whether the side panel for the selection is shown. Opened from the cell menu (or when a
    /// draft row is added), closed with its ×; a plain click only selects.
    detail_open: bool,
    grid_focus: FocusHandle,
    /// Open cell-anchored peek popover: `((loaded_row, col), target)`.
    popover: Option<((usize, usize), FkTarget)>,
    /// Grid scroll offsets when `popover` opened; changing either closes it.
    popover_scroll: Option<(Pixels, Pixels)>,
    /// Cell (row, column) being edited in `edit_input`.
    editing: Option<(GridRow, usize)>,
    edit_input: Entity<InputState>,
    edit_error: Option<String>,
    /// Why the last double-clicked cell could not be edited.
    edit_hint: Option<&'static str>,
    staged: StagedChanges,
    show_preview: bool,
    committing: bool,
    commit_status: Option<CommitStatus>,
    list_scroll: UniformListScrollHandle,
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
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    _subscriptions: Vec<Subscription>,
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

/// Emitted when the embedded [`StructureEditor`]'s uncommitted dirty state changes.
pub struct SchemaDirtyChanged;

impl EventEmitter<SchemaDirtyChanged> for TableView {}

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
        let filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("e.g. amount > 10 AND kind = 'x'"));
        if let Some(ref filter) = initial_filter {
            filter_input.update(cx, |s, cx| s.set_value(filter.clone(), window, cx));
        }
        let edit_input = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe(
                &filter_input,
                |this: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.apply_filter(cx);
                    }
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
            sort: None,
            filter: initial_filter,
            filter_input,
            filter_error: None,
            selection: RowSelection::default(),
            selected_draft: None,
            selected_cell: None,
            detail_open: false,
            grid_focus: cx.focus_handle(),
            popover: None,
            popover_scroll: None,
            editing: None,
            edit_input,
            edit_error: None,
            edit_hint: None,
            staged: StagedChanges::default(),
            show_preview: false,
            committing: false,
            commit_status: None,
            list_scroll: UniformListScrollHandle::new(),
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
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            _subscriptions: subscriptions,
        };
        view.load_schema(cx);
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
        if let Some((editor, _)) = &self.structure {
            editor.update(cx, |e, cx| e.set_connection(connection, cx));
        }
        cx.notify();
    }

    /// Returns this view's driver object reference.
    pub fn object(&self) -> &str {
        &self.object
    }

    /// Switches the view to Structure mode (used by `Open Structure` in the worktree tree).
    pub fn set_mode_structure(&mut self, cx: &mut Context<Self>) {
        self.set_mode(Mode::Structure, cx);
    }

    /// Updates this view after its table was renamed, clearing staged data and schema edits
    /// and reloading the introspected schema and current data page under `new_object`.
    pub fn rename_object(&mut self, new_object: String, cx: &mut Context<Self>) {
        self.object = new_object;
        self.clear_staged_data_state();
        self.filter_error = None;
        self.page_error = None;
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
        self.clear_staged_data_state();
        self.offset = 0;
        self.load_page(cx);
    }

    /// Reloads schema and data when another tab for the same object committed DDL changes.
    pub fn refresh_after_external_schema_change(&mut self, cx: &mut Context<Self>) {
        self.load_schema(cx);
        if !self.inspector_only {
            self.load_page(cx);
        }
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

    fn clear_staged_data_state(&mut self) {
        self.staged.discard();
        self.selection.clear();
        self.selected_draft = None;
        self.selected_cell = None;
        self.editing = None;
        self.edit_error = None;
        self.edit_hint = None;
        self.show_preview = false;
        self.commit_status = None;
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
                Err(e) => Err(LoadError::Other(format!("background task failed: {e}"))),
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
                .ok_or_else(|| LoadError::Other(format!("object not found: {object}")))
        });
        self.schema_tasks.push(job.abort_handle());
        Self::on_done(cx, job, |view, result, cx| {
            view.schema = result.into();
            if let Loadable::Ready(object) = &view.schema
                && let Some((editor, _)) = &view.structure
            {
                let object = object.clone();
                editor.update(cx, |e, cx| e.reload_schema(object, cx));
            }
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
        self.popover = Some(((r, c), target.clone()));
        self.popover_scroll = Some(self.scroll_offsets());
        self.start_peek(POPOVER_SLOT, target, cx);
    }

    fn peek_selected_cell(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_some() {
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
            sort: None,
            filter: Some(target.filter),
        };
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.fetch_page(&db, request).await?)
        });
        self.peek_tasks.insert(slot, job.abort_handle());
        Self::on_done(cx, job, move |view, result, _| {
            view.peeks
                .finish(slot, gen_id, result.map_err(|e| e.to_string()));
        });
        cx.notify();
    }

    fn toggle_peek(&mut self, slot: usize, target: FkTarget, cx: &mut Context<Self>) {
        if self.peeks.is_open(slot) {
            self.peeks.close(slot);
            if let Some(job) = self.peek_tasks.remove(&slot) {
                job.abort();
            }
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
        if let Some(job) = self.in_flight.take() {
            job.abort();
        }
        self.loading = true;
        self.page_error = None;
        let request = PageRequest {
            object: self.object.clone(),
            limit: PAGE_SIZE,
            offset: self.offset,
            sort: self.sort.clone(),
            filter: self.filter.clone(),
        };
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.fetch_page(&db, request).await?)
        });
        self.in_flight = Some(job.abort_handle());
        Self::on_done(cx, job, |view, result, _| {
            view.in_flight = None;
            view.loading = false;
            match result {
                Ok(result) => {
                    let widths = column_widths(&result);
                    view.page = Some(Page { result, widths });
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
                    view.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
                Err(err) => view.page_error = Some(err.to_string()),
            }
        });
        cx.notify();
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        let text = self.filter_input.read(cx).value().to_string();
        match check_filter(self.engine, self.access, &self.object, &text) {
            Ok(filter) => {
                self.filter_error = None;
                self.filter = filter;
                self.offset = 0;
                self.load_page(cx);
            }
            Err(err) => self.filter_error = Some(err),
        }
        cx.notify();
    }

    fn toggle_sort(&mut self, column: &str, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.sort = next_sort(self.sort.as_ref(), column);
        self.offset = 0;
        self.load_page(cx);
    }

    fn go_to_offset(&mut self, offset: u64, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.offset = offset;
        self.load_page(cx);
    }

    /// Why cells cannot be edited right now (`None` when they can).
    fn edit_blocked(&self) -> Option<&'static str> {
        match &self.schema {
            Loadable::Ready(schema) => edit_block_reason(schema, self.access),
            Loadable::Loading => Some("Loading the table structure…"),
            Loadable::Failed(_) => Some("The table structure could not be loaded"),
        }
    }

    /// Why new rows cannot be inserted right now (`None` when they can).
    fn insert_blocked(&self) -> Option<&'static str> {
        match &self.schema {
            Loadable::Ready(schema) => insert_block_reason(schema, self.access),
            Loadable::Loading => Some("Loading the table structure…"),
            Loadable::Failed(_) => Some("The table structure could not be loaded"),
        }
    }

    /// Primary key of page row `row`, when the table is editable and the key is in the page.
    fn editable_row_pk(&self, row: usize) -> Option<Vec<(String, Value)>> {
        if self.edit_blocked().is_some() || self.committing {
            return None;
        }
        let (Loadable::Ready(schema), Some(page)) = (&self.schema, &self.page) else {
            return None;
        };
        row_pk(
            &schema.columns,
            &page.result.columns,
            page.result.rows.get(row)?,
        )
    }

    fn select_loaded_cell(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Clicking elsewhere abandons an unfinished edit.
        self.editing = None;
        self.edit_error = None;
        self.edit_hint = None;
        self.selected_draft = None;
        let same_single = self.selection.len() == 1 && self.selection.contains(row);
        if !same_single {
            self.clear_peeks();
        } else {
            self.close_popover(cx);
        }
        self.selection.select_only(row);
        self.selected_cell = Some((GridRow::Loaded(row), col));
        self.grid_focus.focus(window, cx);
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
        self.clear_peeks();
        self.selection.clear();
        self.selected_draft = Some(draft_id);
        self.selected_cell = Some((GridRow::Draft(draft_id), col));
        self.grid_focus.focus(window, cx);
        cx.notify();
    }

    /// Moves the selected cell `rows` down and `cols` right (negative: up/left), clamped to the
    /// grid, and scrolls it into view on both axes. Does nothing without a selected cell.
    fn move_selected_cell(
        &mut self,
        rows: isize,
        cols: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(page), Some((row, col))) = (&self.page, self.selected_cell) else {
            return;
        };
        let drafts: Vec<u64> = self.staged.inserts.iter().map(|d| d.id).collect();
        let total = drafts.len() + page.result.rows.len();
        let col_count = page.widths.len();
        if total == 0 || col_count == 0 {
            return;
        }
        let widths: Vec<f32> = page.widths.iter().map(|w| f32::from(*w)).collect();
        let display = match row {
            GridRow::Draft(id) => match drafts.iter().position(|&d| d == id) {
                Some(i) => i,
                None => return,
            },
            GridRow::Loaded(r) => drafts.len() + r,
        };
        let display = display.saturating_add_signed(rows).min(total - 1);
        let col = col.saturating_add_signed(cols).min(col_count - 1);
        match drafts.get(display) {
            Some(&id) => self.select_draft_cell(id, col, window, cx),
            None => self.select_loaded_cell(display - drafts.len(), col, window, cx),
        }
        self.list_scroll
            .scroll_to_item(display, ScrollStrategy::Nearest);
        let offset = self.h_scroll.offset();
        let viewport = f32::from(self.h_scroll.bounds().size.width);
        let scrolled = -f32::from(offset.x);
        let target = scroll_x_to_reveal(&widths, col, scrolled, viewport);
        if target != scrolled {
            self.h_scroll.set_offset(point(px(-target), offset.y));
        }
    }

    fn open_detail(&mut self, cx: &mut Context<Self>) {
        self.detail_open = true;
        cx.notify();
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
        let ctrl_or_cmd = modifiers.secondary(cx) || modifiers.control;
        if modifiers.shift {
            self.editing = None;
            self.edit_error = None;
            self.edit_hint = None;
            self.selected_draft = None;
            self.clear_peeks();
            self.selection.select_range(row);
            self.selected_cell = Some((GridRow::Loaded(row), col));
            self.grid_focus.focus(window, cx);
            cx.notify();
            return;
        }
        if ctrl_or_cmd {
            self.editing = None;
            self.edit_error = None;
            self.edit_hint = None;
            self.selected_draft = None;
            self.clear_peeks();
            self.selection.toggle(row);
            self.selected_cell = if self.selection.contains(row) {
                Some((GridRow::Loaded(row), col))
            } else {
                self.selection
                    .rows()
                    .last()
                    .map(|&r| (GridRow::Loaded(r), col))
            };
            self.grid_focus.focus(window, cx);
            cx.notify();
            return;
        }
        self.select_loaded_cell(row, col, window, cx);
        if click_count >= 2 {
            self.start_edit(GridRow::Loaded(row), col, window, cx);
            cx.notify();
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
            self.start_edit(GridRow::Draft(draft_id), col, window, cx);
            cx.notify();
        }
    }

    fn add_empty_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.insert_blocked().is_some() || self.committing || self.page.is_none() {
            return;
        }
        let id = self.staged.add_empty_draft();
        self.commit_status = None;
        self.detail_open = true;
        self.select_draft_cell(id, 0, window, cx);
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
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
        let id =
            self.staged
                .add_duplicate_draft(self.engine, schema, &page.result.columns, &shown_row);
        self.commit_status = None;
        self.detail_open = true;
        self.select_draft_cell(id, 0, window, cx);
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn remove_draft(&mut self, draft_id: u64, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.staged.remove_draft(draft_id);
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
        if self.staged.is_empty() {
            self.show_preview = false;
        }
        self.commit_status = None;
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
        if self.staged.is_empty() {
            self.show_preview = false;
        }
        self.clear_peeks();
        self.commit_status = None;
        cx.notify();
    }

    fn restore_loaded_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(pk) = self.editable_row_pk(row) else {
            return;
        };
        self.staged.unmark_deleted(&pk);
        if self.staged.is_empty() {
            self.show_preview = false;
        }
        self.clear_peeks();
        self.commit_status = None;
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
        self.commit_status = Some(CommitStatus::Done("Copied".into()));
        cx.notify();
    }

    fn copy_selected_cell(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if let Some((row, col)) = self.selected_cell {
            self.copy_cell(row, col, cx);
        }
    }

    fn copy_loaded_rows(&mut self, rows: &[usize], format: CopyFormat, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let shown: Vec<Vec<Value>> = rows.iter().filter_map(|&r| self.row_values(r)).collect();
        if shown.is_empty() {
            return;
        }
        let text = format_rows(
            format,
            self.engine,
            &self.object,
            &page.result.columns,
            &shown,
        );
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.commit_status = Some(CommitStatus::Done("Copied".into()));
        cx.notify();
    }

    fn copy_draft_row(&mut self, draft_id: u64, format: CopyFormat, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let Some(draft) = self.staged.draft(draft_id) else {
            return;
        };
        let text = format_draft_row(
            format,
            self.engine,
            &self.object,
            &page.result.columns,
            draft,
        );
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.commit_status = Some(CommitStatus::Done("Copied".into()));
        cx.notify();
    }

    fn delete_selected_rows_action(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if let Some(draft_id) = self.selected_draft {
            self.remove_draft(draft_id, cx);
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
        if self.selection.contains(row) && self.selection.len() > 1 {
            self.editing = None;
            self.edit_error = None;
            self.edit_hint = None;
            self.selected_draft = None;
            self.selected_cell = Some((GridRow::Loaded(row), col));
            self.grid_focus.focus(window, cx);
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
                    self.edit_hint = Some("Restore row before editing");
                    return;
                }
                let (Some(page), Loadable::Ready(schema)) = (&self.page, &self.schema) else {
                    return;
                };
                let column = &page.result.columns[col].name;
                if !column_editable(&schema.columns, column) {
                    self.edit_hint = Some("Primary key columns are read-only");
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
        match row {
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
                match parse_new_cell_input(data_type, &text) {
                    Ok(value) => {
                        self.staged.set_draft_value(draft_id, col_name, value);
                        self.commit_status = None;
                        self.editing = None;
                        self.edit_error = None;
                        self.clear_peeks();
                    }
                    Err(err) => self.edit_error = Some(err),
                }
            }
            GridRow::Loaded(r) => {
                let (Some(pk), Some(page)) = (self.editable_row_pk(r), &self.page) else {
                    self.editing = None;
                    cx.notify();
                    return;
                };
                let column = page.result.columns[col].name.clone();
                let original = page.result.rows[r][col].clone();
                match parse_cell_input(&original, &text) {
                    Ok(value) => {
                        self.staged
                            .edits
                            .stage_against_original(pk, column, value, &original);
                        self.commit_status = None;
                        self.editing = None;
                        self.edit_error = None;
                        self.clear_peeks();
                    }
                    Err(err) => self.edit_error = Some(err),
                }
            }
        }
        cx.notify();
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        self.edit_error = None;
        cx.notify();
    }

    fn set_null(&mut self, row: usize, col: usize, cx: &mut Context<Self>) {
        let (Some(pk), Some(page)) = (self.editable_row_pk(row), &self.page) else {
            return;
        };
        if self.staged.is_deleted(&pk) {
            return;
        }
        let column = page.result.columns[col].name.clone();
        let original = page.result.rows[row][col].clone();
        self.staged
            .edits
            .stage_against_original(pk, column, Value::Null, &original);
        if self.editing == Some((GridRow::Loaded(row), col)) {
            self.editing = None;
        }
        self.clear_peeks();
        self.commit_status = None;
        cx.notify();
    }

    fn set_draft_null(&mut self, draft_id: u64, col: usize, cx: &mut Context<Self>) {
        if self.committing || self.insert_blocked().is_some() {
            return;
        }
        let Some(page) = &self.page else {
            return;
        };
        let Some(column) = page.result.columns.get(col) else {
            return;
        };
        self.staged
            .set_draft_value(draft_id, column.name.clone(), Value::Null);
        if self.editing == Some((GridRow::Draft(draft_id), col)) {
            self.editing = None;
            self.edit_error = None;
        }
        self.commit_status = None;
        cx.notify();
    }

    fn use_draft_default(&mut self, draft_id: u64, col: usize, cx: &mut Context<Self>) {
        if self.committing || self.insert_blocked().is_some() {
            return;
        }
        let Some(page) = &self.page else {
            return;
        };
        let Some(column) = page.result.columns.get(col) else {
            return;
        };
        self.staged.clear_draft_value(draft_id, &column.name);
        if self.editing == Some((GridRow::Draft(draft_id), col)) {
            self.editing = None;
            self.edit_error = None;
        }
        self.commit_status = None;
        cx.notify();
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.staged.discard();
        self.selected_draft = None;
        if matches!(self.selected_cell, Some((GridRow::Draft(_), _))) {
            self.selected_cell = None;
        }
        if matches!(self.editing, Some((GridRow::Draft(_), _))) {
            self.editing = None;
            self.edit_error = None;
        }
        self.show_preview = false;
        self.commit_status = None;
        self.clear_peeks();
        cx.notify();
    }

    /// Applies every staged mutation (deletes, updates, inserts) in one atomic driver
    /// transaction. Staged changes stay visible while committing so there is no flicker and
    /// any failure (including background task failure) leaves them intact for retry.
    fn commit(&mut self, cx: &mut Context<Self>) {
        if self.committing || self.staged.is_empty() {
            return;
        }
        let needs_edit_perm = !self.staged.deletes.is_empty() || !self.staged.edits.is_empty();
        let needs_insert_perm = !self.staged.inserts.is_empty();
        if (needs_edit_perm && self.edit_blocked().is_some())
            || (needs_insert_perm && self.insert_blocked().is_some())
        {
            return;
        }
        self.committing = true;
        self.editing = None;
        self.commit_status = None;
        let mutations = self.staged.mutations();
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
            match result {
                Ok(affected) => {
                    view.staged.discard();
                    view.selection.clear();
                    view.selected_draft = None;
                    view.selected_cell = None;
                    view.show_preview = false;
                    view.commit_status = Some(match unmatched_edits_warning(affected, count) {
                        Some(warning) => CommitStatus::Warning(format!("Committed. {warning}")),
                        None => CommitStatus::Done(format!(
                            "Committed: {count} {} ({affected} row{} affected)",
                            if count == 1 { "change" } else { "changes" },
                            if affected == 1 { "" } else { "s" }
                        )),
                    });
                    view.load_page(cx);
                }
                Err(err) => {
                    view.commit_status = Some(CommitStatus::Failed(format!("Commit failed: {err}")))
                }
            }
        });
        cx.notify();
    }

    /// Reloads the current page after an external import commits into this table.
    pub fn reload_after_import(&mut self, cx: &mut Context<Self>) {
        self.load_page(cx);
    }

    fn can_import(&self) -> bool {
        let is_view = matches!(&self.schema, Loadable::Ready(s) if s.kind.contains("view"));
        self.access != AccessMode::ReadOnly && !is_view && !self.committing
    }

    fn import_tooltip(&self) -> &'static str {
        if self.access == AccessMode::ReadOnly {
            "Connection is read-only"
        } else if matches!(&self.schema, Loadable::Ready(s) if s.kind.contains("view")) {
            "Views are read-only"
        } else {
            "Import CSV, TSV, JSON, or JSONL into this table"
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let toggle = |id: &'static str, label: &'static str, mode: Mode| {
            Button::new(id)
                .label(label)
                .xsmall()
                .ghost()
                .selected(self.mode == mode)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_mode(mode, cx)))
        };
        let add_disabled =
            self.insert_blocked().is_some() || self.committing || self.page.is_none();
        let success = p.success;
        let add_row_btn = div()
            .id("table-add-row")
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(24.))
            .px_2()
            .rounded(px(6.))
            .border_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .bg(with_alpha(success, 0.12))
            .border_color(with_alpha(success, 0.32))
            .text_color(rgb(success))
            .when(add_disabled, |d| d.opacity(0.4))
            .when(!add_disabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(with_alpha(success, 0.22)))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.add_empty_row(window, cx)
                    }))
            })
            .child("+ Row");
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .bg(rgb(p.tabbar))
            .border_b_1()
            .border_color(rgb(p.border))
            .text_sm()
            .when(!self.inspector_only, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_0p5()
                        .p(px(2.))
                        .rounded(px(6.))
                        .bg(rgb(p.bg))
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(toggle("mode-data", "Data", Mode::Data))
                        .child(toggle("mode-structure", "Structure", Mode::Structure)),
                )
            })
            .when(self.inspector_only, |d| {
                d.child(div().flex_none().truncate().child(self.object.clone()))
            })
            .child(div().flex_1().min_w_0())
            .when(self.mode == Mode::Data, |d| {
                d.when_some(self.edit_blocked(), |d, reason| {
                    d.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(rgb(p.warning))
                            .child(format!("Editing disabled: {reason}")),
                    )
                })
                .child(add_row_btn)
                .child(v_sep(p))
                .child(
                    ghost_button("table-refresh", "Refresh", Some(IconName::RefreshCw))
                        .flex_none()
                        .disabled(self.committing)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_page(cx))),
                )
                .child(
                    ghost_button("table-import", "Import", Some(IconName::Upload))
                        .flex_none()
                        .disabled(!self.can_import())
                        .tooltip(self.import_tooltip())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.emit(OpenImportData(this.object.clone()));
                        })),
                )
                .child(
                    ghost_button("table-export", "Export", Some(IconName::Download))
                        .flex_none()
                        .disabled(!self.can_export())
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_export(window, cx)
                        })),
                )
                .child(v_sep(p))
            })
            .child(access_pill(self.access, cx))
    }

    /// Dedicated full-width WHERE bar + Apply button. Table actions live in the toolbar above
    /// and paging lives in the bottom bar so narrow splits keep plenty of room for filters.
    fn render_filter_bar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        div()
            .flex()
            .flex_none()
            .flex_col()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_3()
                    .py_1()
                    .child(
                        div().flex_1().min_w_0().font_family(mono_font(cx)).child(
                            Input::new(&self.filter_input).small().prefix(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(Icon::new(IconName::Funnel).size_3p5())
                                    .child("WHERE"),
                            ),
                        ),
                    )
                    .child(
                        Button::new("filter-apply")
                            .label("Apply")
                            .small()
                            .outline()
                            .flex_none()
                            .disabled(self.committing)
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.apply_filter(cx)),
                            ),
                    ),
            )
            .when_some(self.filter_error.clone(), |d, err| {
                d.child(error_line(p, format!("Filter rejected: {err}")))
            })
            .when_some(self.page_error.clone(), |d, err| {
                d.child(error_line(p, err))
            })
    }

    fn render_grid(&self, page: &Page, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let schema_columns = match &self.schema {
            Loadable::Ready(schema) => schema.columns.as_slice(),
            _ => &[],
        };
        let header = data_grid::header_row(
            p,
            page.result.columns.iter().enumerate().map(|(c, column)| {
                let name = column.name.clone();
                // Result columns rarely carry the key flag; the table's schema does.
                let pk = column.is_primary_key
                    || schema_columns
                        .iter()
                        .any(|s| s.is_primary_key && s.name == column.name);
                let arrow = match &self.sort {
                    Some(s) if s.column == column.name => Some(match s.direction {
                        SortDirection::Asc => IconName::ArrowUp,
                        SortDirection::Desc => IconName::ArrowDown,
                    }),
                    _ => None,
                };
                data_grid::header_cell(p, c, page.widths[c], column, pk, arrow)
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_sort(&name, cx)),
                    )
            }),
        );
        let total_rows = self.staged.inserts.len() + page.result.rows.len();
        let rows = uniform_list(
            "grid-rows",
            total_rows,
            cx.processor(|this, range: Range<usize>, window, cx| {
                this.render_rows(range, window, cx)
            }),
        );
        data_grid::frame(
            cx,
            header,
            rows,
            &page.widths,
            &self.list_scroll,
            &self.h_scroll,
        )
        .key_context(TABLE_GRID)
        .track_focus(&self.grid_focus)
        .on_action(cx.listener(|this, _: &PeekReference, _, cx| this.peek_selected_cell(cx)))
        .on_action(cx.listener(|this, _: &CopyGridCell, _, cx| this.copy_selected_cell(cx)))
        .on_action(cx.listener(|this, _: &SelectCellUp, window, cx| {
            this.move_selected_cell(-1, 0, window, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectCellDown, window, cx| {
            this.move_selected_cell(1, 0, window, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectCellLeft, window, cx| {
            this.move_selected_cell(0, -1, window, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectCellRight, window, cx| {
            this.move_selected_cell(0, 1, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &DeleteGridRows, _, cx| this.delete_selected_rows_action(cx)),
        )
        .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| this.close_popover(cx)))
        .when(self.loading, |d| d.opacity(0.6))
        .into_any_element()
    }

    /// Shown values of row `r` with staged edits already substituted.
    pub(crate) fn row_values(&self, r: usize) -> Option<Vec<Value>> {
        let page = self.page.as_ref()?;
        let row = page.result.rows.get(r)?;
        let columns = &page.result.columns;
        let schema_columns = match &self.schema {
            Loadable::Ready(schema) => schema.columns.as_slice(),
            _ => &[],
        };
        let pk = (!self.staged.edits.is_empty())
            .then(|| row_pk(schema_columns, columns, row))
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

    /// Builds only the rows in `range` (the visible ones): pinned draft rows at
    /// `0..draft_count`, followed by loaded page rows at `draft_count..`.
    /// Only the columns in view are built (see [`data_grid::columns_in_view`]).
    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = palette(cx);
        let Some(page) = &self.page else {
            return Vec::new();
        };
        let span = data_grid::columns_in_view(&page.widths, &self.h_scroll, window);
        let columns = &page.result.columns;
        let draft_count = self.staged.inserts.len();
        let schema = match &self.schema {
            Loadable::Ready(schema) => Some(schema),
            _ => None,
        };
        let schema_columns = schema.map(|s| s.columns.as_slice()).unwrap_or(&[]);
        let mono = mono_font(cx);
        let weak_self = cx.entity().downgrade();
        range
            .filter_map(|display_index| {
                if display_index < draft_count {
                    let draft_id = self.staged.inserts[display_index].id;
                    let in_view = columns
                        .iter()
                        .enumerate()
                        .skip(span.range.start)
                        .take(span.range.len());
                    let cells = in_view.map(|(c, column)| {
                        let cell_id = display_index * columns.len() + c;
                        let val_opt = self.staged.draft_value(draft_id, &column.name).cloned();
                        let layout_val = val_opt.as_ref().unwrap_or(&Value::Null);
                        let is_selected_cell =
                            self.selected_cell == Some((GridRow::Draft(draft_id), c));
                        let cell = data_grid::body_cell(
                            p,
                            cell_id,
                            page.widths[c],
                            layout_val,
                            false,
                            is_selected_cell,
                        )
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
                        let cell = if self.editing == Some((GridRow::Draft(draft_id), c)) {
                            cell.px(px(2.)).child(
                                div()
                                    .w_full()
                                    .on_action(
                                        cx.listener(|this, _: &Escape, _, cx| this.cancel_edit(cx)),
                                    )
                                    .child(Input::new(&self.edit_input).xsmall()),
                            )
                        } else {
                            let content = match &val_opt {
                                Some(v) => data_grid::cell_value(p, v, false),
                                None => data_grid::default_cell_value(p),
                            };
                            if c == 0 {
                                cell.gap_1()
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(p.success))
                                            .child("+"),
                                    )
                                    .child(content)
                            } else {
                                cell.child(content)
                            }
                        };
                        let weak_menu = weak_self.clone();
                        cell.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, window, cx| {
                                this.select_draft_cell(draft_id, c, window, cx)
                            }),
                        )
                        .context_menu(move |menu, window, cx| {
                            let w_detail = weak_menu.clone();
                            let w_cell = weak_menu.clone();
                            let w_sub = weak_menu.clone();
                            let w_rem = weak_menu.clone();
                            menu.item(PopupMenuItem::new("Row detail").on_click(move |_, _, cx| {
                                w_detail.update(cx, |this, cx| this.open_detail(cx)).ok();
                            }))
                            .separator()
                            .item(
                                PopupMenuItem::new(format!("Copy cell  {COPY_SHORTCUT_LABEL}"))
                                    .on_click(move |_, _, cx| {
                                        w_cell
                                            .update(cx, |this, cx| {
                                                this.copy_cell(GridRow::Draft(draft_id), c, cx)
                                            })
                                            .ok();
                                    }),
                            )
                            .submenu("Copy row", window, cx, move |sub, _, _| {
                                [
                                    ("TSV", CopyFormat::Tsv),
                                    ("CSV", CopyFormat::Csv),
                                    ("JSON", CopyFormat::Json),
                                    ("SQL INSERT", CopyFormat::SqlInsert),
                                ]
                                .into_iter()
                                .fold(sub, |sub, (label, fmt)| {
                                    let w = w_sub.clone();
                                    sub.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                        w.update(cx, |this, cx| {
                                            this.copy_draft_row(draft_id, fmt, cx)
                                        })
                                        .ok();
                                    }))
                                })
                            })
                            .separator()
                            .item(
                                PopupMenuItem::new(format!(
                                    "Remove draft  {DELETE_SHORTCUT_LABEL}"
                                ))
                                .on_click(move |_, _, cx| {
                                    w_rem
                                        .update(cx, |this, cx| this.remove_draft(draft_id, cx))
                                        .ok();
                                }),
                            )
                        })
                        .into_any_element()
                    });
                    let row =
                        data_grid::body_row_with_tone(p, display_index, data_grid::RowTone::Draft);
                    return Some(data_grid::spanned_row(row, &span, cells).into_any_element());
                }

                let r = display_index - draft_count;
                let row = page.result.rows.get(r)?;
                let pk = (!self.staged.edits.is_empty() || !self.staged.deletes.is_empty())
                    .then(|| row_pk(schema_columns, columns, row))
                    .flatten();
                let is_deleted = pk.as_ref().is_some_and(|pk| self.staged.is_deleted(pk));
                let shown_row = self.row_values(r)?;
                let selected = self.selection.contains(r);
                let tone = if is_deleted {
                    data_grid::RowTone::Deleted
                } else if selected {
                    data_grid::RowTone::Selected
                } else {
                    data_grid::RowTone::Normal
                };
                let target_rows: Vec<usize> = if selected && self.selection.len() > 1 {
                    self.selection.rows()
                } else {
                    vec![r]
                };
                let can_duplicate =
                    self.insert_blocked().is_none() && !self.committing && target_rows.len() == 1;
                let can_delete = self.edit_blocked().is_none() && !self.committing;
                let all_targets_deleted = can_delete
                    && target_rows.iter().all(|&tr| {
                        self.editable_row_pk(tr)
                            .is_some_and(|pk| self.staged.is_deleted(&pk))
                    });
                let ref_entries: Vec<(String, FkTarget)> = match &self.referencing {
                    Loadable::Ready(keys) => keys
                        .iter()
                        .filter_map(|key| {
                            let target = referencing_target(
                                self.engine,
                                self.access,
                                &self.key.database,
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
                let in_view = columns
                    .iter()
                    .enumerate()
                    .skip(span.range.start)
                    .take(span.range.len());
                let cells = in_view.map(|(c, column)| {
                    let staged = (!is_deleted)
                        .then(|| {
                            pk.as_ref()
                                .and_then(|pk| self.staged.edits.get(pk, &column.name))
                        })
                        .flatten();
                    let value = if is_deleted { &row[c] } else { &shown_row[c] };
                    let cell_id = display_index * columns.len() + c;
                    let cell_targets: Vec<FkTarget> =
                        if self.editing == Some((GridRow::Loaded(r), c)) {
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
                    let is_selected_cell = self.selected_cell == Some((GridRow::Loaded(r), c));
                    let cell = data_grid::body_cell(
                        p,
                        cell_id,
                        page.widths[c],
                        value,
                        staged.is_some(),
                        is_selected_cell,
                    )
                    .when(jump.is_some(), |d| d.pr(px(22.)))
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
                    let cell = if self.editing == Some((GridRow::Loaded(r), c)) {
                        cell.px(px(2.)).child(
                            div()
                                .w_full()
                                .on_action(
                                    cx.listener(|this, _: &Escape, _, cx| this.cancel_edit(cx)),
                                )
                                .child(Input::new(&self.edit_input).xsmall()),
                        )
                    } else {
                        cell.child(data_grid::cell_value(p, value, staged.is_some()))
                            .when_some(jump, |d, target| {
                                let tip = target.tooltip();
                                d.child(data_grid::fk_arrow(p, cell_id, tip).on_click(cx.listener(
                                    move |_, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        cx.emit(OpenJump(target.clone()));
                                    },
                                )))
                            })
                    };
                    let menu_targets = cell_targets;
                    let menu_refs = ref_entries.clone();
                    let menu_rows = target_rows.clone();
                    let weak_menu = weak_self.clone();
                    let cell_el: AnyElement = cell
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, window, cx| {
                                this.right_click_loaded_cell(r, c, window, cx)
                            }),
                        )
                        .context_menu(move |mut menu, window, cx| {
                            let has_fk = !menu_targets.is_empty() || !menu_refs.is_empty();
                            for target in &menu_targets {
                                let preview_target = target.clone();
                                let w_preview = weak_menu.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(format!(
                                        "Preview {} row  {PEEK_SHORTCUT_LABEL}",
                                        target.table
                                    ))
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
                                    PopupMenuItem::new(format!("Open {} in new tab", target.table))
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
                                    "Referenced by",
                                    window,
                                    cx,
                                    move |mut sub, _, _| {
                                        for (label, target) in &sub_refs {
                                            let t = target.clone();
                                            let w = w_sub.clone();
                                            sub = sub.item(
                                                PopupMenuItem::new(label.clone()).on_click(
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
                            let w_detail = weak_menu.clone();
                            menu = menu
                                .item(PopupMenuItem::new("Row detail").on_click(move |_, _, cx| {
                                    w_detail.update(cx, |this, cx| this.open_detail(cx)).ok();
                                }))
                                .separator();
                            let w_cell = weak_menu.clone();
                            menu = menu.item(
                                PopupMenuItem::new(format!("Copy cell  {COPY_SHORTCUT_LABEL}"))
                                    .on_click(move |_, _, cx| {
                                        w_cell
                                            .update(cx, |this, cx| {
                                                this.copy_cell(GridRow::Loaded(r), c, cx)
                                            })
                                            .ok();
                                    }),
                            );
                            let copy_rows_label = if menu_rows.len() > 1 {
                                format!("Copy {} rows", menu_rows.len())
                            } else {
                                "Copy row".to_string()
                            };
                            let rows_for_copy = menu_rows.clone();
                            let w_copy_rows = weak_menu.clone();
                            menu = menu.submenu(copy_rows_label, window, cx, move |sub, _, _| {
                                [
                                    ("TSV", CopyFormat::Tsv),
                                    ("CSV", CopyFormat::Csv),
                                    ("JSON", CopyFormat::Json),
                                    ("SQL INSERT", CopyFormat::SqlInsert),
                                ]
                                .into_iter()
                                .fold(sub, |sub, (label, fmt)| {
                                    let w = w_copy_rows.clone();
                                    let rows_vec = rows_for_copy.clone();
                                    sub.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                        w.update(cx, |this, cx| {
                                            this.copy_loaded_rows(&rows_vec, fmt, cx)
                                        })
                                        .ok();
                                    }))
                                })
                            });
                            if can_duplicate || can_delete {
                                menu = menu.separator();
                            }
                            if can_duplicate {
                                let w_dup = weak_menu.clone();
                                menu = menu.item(PopupMenuItem::new("Duplicate row").on_click(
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
                                    (true, 1) => "Restore row".to_string(),
                                    (true, n) => format!("Restore {n} rows"),
                                    (false, 1) => format!("Delete row  {DELETE_SHORTCUT_LABEL}"),
                                    (false, n) => {
                                        format!("Delete {n} rows  {DELETE_SHORTCUT_LABEL}")
                                    }
                                };
                                let w_del = weak_menu.clone();
                                let rows_for_del = menu_rows.clone();
                                menu = menu.item(PopupMenuItem::new(delete_label).on_click(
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
                        })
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
                            .p_2()
                            .child(fk_peek::peek_popover_card(
                                p,
                                target,
                                state,
                                mono.clone(),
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
                        cell_el
                    }
                });
                let row = data_grid::body_row_with_tone(p, r, tone);
                Some(data_grid::spanned_row(row, &span, cells).into_any_element())
            })
            .collect()
    }

    /// Side panel for the current selection: draft row detail, multi-row summary, or single
    /// loaded row detail.
    fn render_detail_panel(&self, page: &Page, cx: &mut Context<Self>) -> Option<Div> {
        if !self.detail_open {
            return None;
        }
        if let Some(draft_id) = self.selected_draft {
            return self.render_draft_detail(page, draft_id, cx);
        }
        let rows = self.selection.rows();
        if rows.len() > 1 {
            return Some(self.render_multi_row_detail(&rows, cx));
        }
        let &r = rows.first()?;
        self.render_row_detail(page, r, cx)
    }

    fn render_draft_detail(
        &self,
        page: &Page,
        draft_id: u64,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let _draft = self.staged.draft(draft_id)?;
        let p = palette(cx);
        let schema_columns = match &self.schema {
            Loadable::Ready(schema) => schema.columns.as_slice(),
            _ => &[],
        };
        let mono = mono_font(cx);
        let fields = page.result.columns.iter().enumerate().map(|(c, column)| {
            let val_opt = self.staged.draft_value(draft_id, &column.name);
            // SQLite reports `INTEGER PRIMARY KEY` as nullable; keys are never offered Set NULL.
            let nullable = schema_columns
                .iter()
                .find(|s| s.name == column.name)
                .is_some_and(|s| s.nullable && !s.is_primary_key);
            let can_use_default = val_opt.is_some();
            let can_set_null = nullable && val_opt != Some(&Value::Null);
            div()
                .px_3()
                .py_1p5()
                .flex()
                .flex_col()
                .gap_0p5()
                .border_b_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(column.name.clone()),
                        )
                        .when(can_use_default, |d| {
                            d.child(
                                Button::new(("draft-default", c))
                                    .label("Use DEFAULT")
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.use_draft_default(draft_id, c, cx)
                                    })),
                            )
                        })
                        .when(can_set_null, |d| {
                            d.child(
                                Button::new(("draft-null", c))
                                    .label("Set NULL")
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_draft_null(draft_id, c, cx)
                                    })),
                            )
                        }),
                )
                .child(match val_opt {
                    Some(value) => div()
                        .px_1()
                        .rounded(px(4.))
                        .font_family(mono.clone())
                        .text_size(px(data_grid::MONO_SIZE))
                        .bg(with_alpha(p.success, 0.13))
                        .when(*value == Value::Null, |d| {
                            d.italic().text_color(rgb(p.muted))
                        })
                        .child(value.to_string()),
                    None => div()
                        .px_1()
                        .font_family(mono.clone())
                        .text_size(px(data_grid::MONO_SIZE))
                        .italic()
                        .text_color(rgb(p.muted))
                        .child("DEFAULT"),
                })
        });
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w(px(300.))
                .h_full()
                .border_l_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.sidebar))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .text_xs()
                        .child(
                            div()
                                .flex_1()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.success))
                                .child(format!("NEW ROW #{draft_id}")),
                        )
                        .child(
                            Button::new("draft-detail-close")
                                .label("×")
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.detail_open = false;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("draft-detail")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(fields),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_1p5()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.tabbar))
                        .child(
                            Button::new("draft-detail-copy")
                                .label("Copy")
                                .icon(Icon::new(IconName::Copy))
                                .xsmall()
                                .ghost()
                                .tooltip("Copy row as TSV")
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.copy_draft_row(draft_id, CopyFormat::Tsv, cx)
                                })),
                        )
                        .child(div().flex_1())
                        .child({
                            let danger = p.danger;
                            let disabled = self.committing;
                            div()
                                .id("draft-remove")
                                .flex()
                                .flex_none()
                                .items_center()
                                .h(px(22.))
                                .px_2()
                                .rounded(px(5.))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(danger))
                                .when(disabled, |d| d.opacity(0.4))
                                .when(!disabled, |d| {
                                    d.cursor_pointer()
                                        .hover(move |s| s.bg(with_alpha(danger, 0.14)))
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.remove_draft(draft_id, cx)
                                            },
                                        ))
                                })
                                .child("Remove draft")
                        }),
                ),
        )
    }

    fn render_multi_row_detail(&self, rows: &[usize], cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let n = rows.len();
        let can_delete = self.edit_blocked().is_none() && !self.committing;
        let all_deleted = rows.iter().all(|&r| {
            self.editable_row_pk(r)
                .is_some_and(|pk| self.staged.is_deleted(&pk))
        });
        let rows_owned = rows.to_vec();
        let delete_label = if all_deleted {
            format!("Restore {n} rows")
        } else {
            format!("Delete {n} rows")
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(300.))
            .h_full()
            .border_l_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.sidebar))
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(div().flex_1().child(format!("{n} ROWS SELECTED")))
                    .child(
                        Button::new("multi-detail-close")
                            .label("×")
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.detail_open = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(format!("{n} rows selected in this page.")),
                    )
                    .when(can_delete, |d| {
                        let btn = if all_deleted {
                            ghost_button("multi-restore-rows", delete_label.clone(), None)
                        } else {
                            danger_button("multi-delete-rows", delete_label.clone(), None)
                        };
                        d.child(
                            btn.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.delete_or_toggle_loaded_rows(&rows_owned, cx)
                            })),
                        )
                    }),
            )
    }

    /// Side panel listing the selected row's columns, with "Set NULL" per nullable column,
    /// row actions, inline FK peeks and links, and a "Referenced by" section at the bottom.
    fn render_row_detail(&self, page: &Page, r: usize, cx: &mut Context<Self>) -> Option<Div> {
        let p = palette(cx);
        let row = page.result.rows.get(r)?;
        let shown_row = self.row_values(r)?;
        let pk = self.editable_row_pk(r);
        let is_deleted = pk.as_ref().is_some_and(|pk| self.staged.is_deleted(pk));
        let can_duplicate = self.insert_blocked().is_none() && !self.committing;
        let schema = match &self.schema {
            Loadable::Ready(schema) => Some(schema),
            _ => None,
        };
        let schema_columns = schema.map(|s| s.columns.as_slice()).unwrap_or(&[]);
        let mono = mono_font(cx);
        let fields = page.result.columns.iter().enumerate().map(|(c, column)| {
            let staged = (!is_deleted)
                .then(|| {
                    pk.as_ref()
                        .and_then(|pk| self.staged.edits.get(pk, &column.name))
                })
                .flatten();
            let value = staged.unwrap_or(&row[c]);
            // SQLite reports `INTEGER PRIMARY KEY` as nullable; keys are never offered.
            let nullable = schema_columns
                .iter()
                .find(|s| s.name == column.name)
                .is_some_and(|s| s.nullable && !s.is_primary_key);
            let can_set_null = !is_deleted && pk.is_some() && nullable && *value != Value::Null;
            let fk_links: Vec<(usize, FkTarget)> = schema
                .map(|s| {
                    s.foreign_keys
                        .iter()
                        .enumerate()
                        .filter(|(_, fk)| fk.columns.iter().any(|col| col == &column.name))
                        .filter_map(|(idx, fk)| {
                            fk_target(
                                self.engine,
                                self.access,
                                &self.key.database,
                                fk,
                                &page.result.columns,
                                &shown_row,
                            )
                            .map(|t| (idx, t))
                        })
                        .collect()
                })
                .unwrap_or_default();
            div()
                .px_3()
                .py_1p5()
                .flex()
                .flex_col()
                .gap_0p5()
                .border_b_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(column.name.clone()),
                        )
                        .when(can_set_null, |d| {
                            d.child(
                                Button::new(("set-null", c))
                                    .label("Set NULL")
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_null(r, c, cx)
                                    })),
                            )
                        }),
                )
                .child(
                    div()
                        .px_1()
                        .rounded(px(4.))
                        .font_family(mono.clone())
                        .text_size(px(data_grid::MONO_SIZE))
                        .when(staged.is_some(), |d| {
                            d.bg(with_alpha(p.staged, p.staged_bg_alpha))
                                .border_1()
                                .border_color(with_alpha(p.staged, p.staged_border_alpha))
                        })
                        .when(*value == Value::Null, |d| d.italic())
                        .when(*value == Value::Null && staged.is_none(), |d| {
                            d.text_color(rgb(p.muted))
                        })
                        .child(value.to_string()),
                )
                .children(fk_links.into_iter().map(|(fk_idx, target)| {
                    let open = self.peeks.is_open(fk_idx);
                    let peek_state = self.peeks.get(fk_idx);
                    let toggle_target = target.clone();
                    let jump_target = target.clone();
                    let table_name = target.table.clone();
                    let mono_inner = mono.clone();
                    let accent = p.accent;
                    div()
                        .mt_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .id(("fk-peek-toggle", c * 1024 + fk_idx))
                                        .w(px(16.))
                                        .h(px(16.))
                                        .rounded(px(3.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(rgb(p.muted))
                                        .hover(move |s| {
                                            s.text_color(rgb(accent)).bg(with_alpha(accent, 0.14))
                                        })
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.toggle_peek(fk_idx, toggle_target.clone(), cx);
                                            },
                                        ))
                                        .child(if open { "▾" } else { "▸" }),
                                )
                                .child(
                                    div()
                                        .id(("fk-detail-jump", c * 1024 + fk_idx))
                                        .text_xs()
                                        .text_color(rgb(accent))
                                        .cursor_pointer()
                                        .hover(|s| s.underline())
                                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                            cx.emit(OpenJump(jump_target.clone()));
                                        }))
                                        .child(format!("→ {table_name}")),
                                ),
                        )
                        .when_some(peek_state, |d, state| {
                            d.child(
                                div()
                                    .ml_3()
                                    .pl_2()
                                    .py_1()
                                    .border_l_2()
                                    .border_color(rgb(p.border))
                                    .child(fk_peek::peek_body(p, state, &table_name, mono_inner)),
                            )
                        })
                }))
        });
        let referenced_by = match &self.referencing {
            Loadable::Loading => Some(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.muted))
                            .child("Referenced by"),
                    )
                    .child(div().text_xs().text_color(rgb(p.muted)).child("Loading…")),
            ),
            Loadable::Failed(err) => Some(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.muted))
                            .child("Referenced by"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.danger))
                            .child(err.to_string()),
                    ),
            ),
            Loadable::Ready(keys) => {
                let entries: Vec<(String, FkTarget)> = keys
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
                        let label = format!("{}.{}", target.table, key.columns.join(", "));
                        Some((label, target))
                    })
                    .collect();
                (!entries.is_empty()).then(|| {
                    let accent = p.accent;
                    div()
                        .px_3()
                        .py_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.muted))
                                .child("Referenced by"),
                        )
                        .children(entries.into_iter().enumerate().map(|(i, (label, target))| {
                            div()
                                .id(("ref-by", i))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .py_0p5()
                                .text_xs()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(p.hover)))
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    cx.emit(OpenJump(target.clone()));
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .child(label),
                                )
                                .child(div().flex_none().text_color(rgb(accent)).child("→ open"))
                        }))
                })
            }
        };
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .w(px(300.))
                .h_full()
                .border_l_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.sidebar))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(
                            div()
                                .flex_1()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("ROW {}", self.offset + r as u64 + 1)),
                        )
                        .child(
                            Button::new("row-detail-close")
                                .label("×")
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.detail_open = false;
                                    this.clear_peeks();
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .id("row-detail")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(fields)
                        .when_some(referenced_by, |d, section| d.child(section)),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_1p5()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.tabbar))
                        .when(can_duplicate, |d| {
                            d.child(
                                Button::new("row-detail-duplicate")
                                    .label("Duplicate")
                                    .xsmall()
                                    .outline()
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.duplicate_loaded_row(r, window, cx)
                                        },
                                    )),
                            )
                        })
                        .child(
                            Button::new("row-detail-copy")
                                .label("Copy")
                                .icon(Icon::new(IconName::Copy))
                                .xsmall()
                                .ghost()
                                .tooltip("Copy row as TSV")
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.copy_loaded_rows(&[r], CopyFormat::Tsv, cx)
                                })),
                        )
                        .child(div().flex_1())
                        .when(pk.is_some(), |d| {
                            if is_deleted {
                                d.child(
                                    Button::new("row-detail-restore")
                                        .label("Restore")
                                        .xsmall()
                                        .outline()
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.restore_loaded_row(r, cx)
                                            },
                                        )),
                                )
                            } else {
                                let danger = p.danger;
                                d.child(
                                    div()
                                        .id("row-detail-delete")
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .h(px(22.))
                                        .px_2()
                                        .rounded(px(5.))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(danger))
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(with_alpha(danger, 0.14)))
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.delete_or_toggle_loaded_rows(&[r], cx)
                                            },
                                        ))
                                        .child("Delete"),
                                )
                            }
                        }),
                ),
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
                    .text_xs()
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
                .text_xs()
                .child(
                    div()
                        .text_color(rgb(p.muted))
                        .child(format!("Editing {column} — Enter stages, Esc cancels")),
                )
                .when_some(self.edit_error.clone(), |d, err| {
                    d.child(div().text_color(rgb(p.danger)).child(err))
                }),
        )
    }

    /// `rows X–Y of N · ms` with the paging arrows, the outcome of the last commit, and
    /// `N staged edits` with Preview SQL / Discard / Commit; the SQL preview opens above it.
    fn render_bottom_bar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let n = self.staged.len();
        let shown = self.page.as_ref().map_or(0, |p| p.result.rows.len());
        let total = self.page.as_ref().and_then(|p| p.result.total_count);
        let has_prev = self.offset > 0;
        let has_next = self.page.is_some() && has_next_page(self.offset, shown, total);
        let offset = self.offset;
        let label = match &self.page {
            _ if self.loading => "Loading…".to_string(),
            Some(page) => format!(
                "{} · {} ms",
                page_label(offset, shown, total),
                page.result.execution_time_ms
            ),
            None => String::new(),
        };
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
                .text_size(px(data_grid::MONO_SIZE))
                .children(
                    self.staged
                        .preview_sql(self.engine, &self.object)
                        .into_iter()
                        .map(|line| div().whitespace_nowrap().child(line)),
                )
        });
        // In a narrow split the staged-edit controls wrap to a second row, kept on the right,
        // instead of pushing Commit out of the pane.
        let bar = div()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(rgb(p.border))
            .text_size(px(11.))
            .text_color(rgb(p.muted))
            .child(div().flex_none().whitespace_nowrap().child(label))
            .child(
                icon_button("page-prev", IconName::ChevronLeft, "Previous page")
                    .flex_none()
                    .disabled(!has_prev || self.loading || self.committing)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.go_to_offset(offset.saturating_sub(PAGE_SIZE as u64), cx)
                    })),
            )
            .child(
                icon_button("page-next", IconName::ChevronRight, "Next page")
                    .flex_none()
                    .disabled(!has_next || self.loading || self.committing)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.go_to_offset(offset + shown as u64, cx)
                    })),
            )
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
                let deletes = self.staged.delete_count();
                let commit_btn = if deletes > 0 {
                    danger_button(
                        "staged-commit",
                        format!(
                            "Commit ({deletes} {})",
                            if deletes == 1 { "delete" } else { "deletes" }
                        ),
                        None,
                    )
                } else {
                    primary_button("staged-commit", "Commit", None)
                };
                d.child(if self.committing {
                    div().flex_none().child("Committing…")
                } else {
                    div()
                        .flex_none()
                        .text_color(rgb(p.staged_text))
                        .child(self.staged.summary_label())
                })
                .child(
                    ghost_button("staged-preview-toggle", "Preview SQL", None)
                        .flex_none()
                        .selected(self.show_preview)
                        .disabled(self.committing)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.show_preview = !this.show_preview;
                            cx.notify();
                        })),
                )
                .child(
                    ghost_button("staged-discard", "Discard", None)
                        .flex_none()
                        .disabled(self.committing)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.discard(cx))),
                )
                .child(
                    commit_btn
                        .flex_none()
                        .disabled(self.committing)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.commit(cx))),
                )
            });
        div()
            .flex()
            .flex_none()
            .flex_col()
            .children(preview)
            .child(bar)
    }

    fn render_data(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let body = match &self.page {
            Some(page) if page.result.columns.is_empty() => {
                empty_state(p, "No columns").into_any_element()
            }
            Some(page) => div()
                .size_full()
                .flex()
                .child(div().flex_1().min_w_0().child(self.render_grid(page, cx)))
                .children(self.render_detail_panel(page, cx))
                .into_any_element(),
            None if self.loading => empty_state(p, "Loading rows…").into_any_element(),
            None => div().into_any_element(),
        };
        let toast = self.export.render_toast(cx);
        let strip = self.export.render_strip(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_filter_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(body)
                    .children(toast),
            )
            .children(self.render_edit_strip(p))
            .children(strip)
            .child(self.render_bottom_bar(cx))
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
                empty_state(p, "Loading structure…").into_any_element()
            }
            Loadable::Failed(err) => error_line(p, err.to_string()).into_any_element(),
        }
    }
}

impl Render for TableView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_structure_editor(window, cx);
        if self.popover.is_some() && self.popover_scroll != Some(self.scroll_offsets()) {
            self.popover = None;
            self.popover_scroll = None;
            self.peeks.close(POPOVER_SLOT);
            if let Some(job) = self.peek_tasks.remove(&POPOVER_SLOT) {
                job.abort();
            }
            self.grid_focus.focus(window, cx);
        }
        let p = palette(cx);
        let body = match self.mode {
            Mode::Data => self.render_data(cx).into_any_element(),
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
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().child(body))
            .children(self.export.render_dialog())
    }
}

fn v_sep(p: &Palette) -> Div {
    div().w(px(1.)).h(px(16.)).bg(rgb(p.border)).flex_none()
}

fn error_line(p: &Palette, text: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_1()
        .text_xs()
        .text_color(rgb(p.danger))
        .child(text.into())
}
