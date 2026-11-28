//! A Table tab: the paged, virtualized data grid (sortable headers, WHERE bar, row detail,
//! inline edits staged until committed) and a Structure view with the schema inspector.
//! A Schema tab shows the inspector alone. All driver calls run on the tokio runtime.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Selectable as _};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable};
use manta_app::export::dialog::{ExportDialogModel, ExportOrigin};
use manta_app::export::run::{ExportError, ExportProgress, run_export, write_loaded};
use manta_app::form::engine_label;
use manta_app::grid::{
    PAGE_SIZE, check_filter, column_editable, edit_block_reason, edit_text, has_next_page,
    next_sort, page_label, parse_cell_input, reconstruct_ddl, row_pk, unmatched_edits_warning,
};
use manta_app::state::StagedEdits;
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{access_pill, ghost_button, icon_button, primary_button};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, palette, save_ui_prefs, with_alpha,
};
use manta_app::ui::tokens::Palette;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{
    DriverProvider as _, ObjectSchema, PageRequest, QueryResult, SortDirection, SortSpec, Value,
};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::{AbortHandle, JoinHandle};

use crate::Services;
use crate::views::data_grid::{self, column_widths};
use crate::views::export_dialog::{self, ExportDialog, ExportDialogEvent};
use crate::views::export_status::{self, ExportState, ToastActions};
use crate::views::schema_inspector;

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
    selected_row: Option<usize>,
    /// Cell (row, column) being edited in `edit_input`.
    editing: Option<(usize, usize)>,
    edit_input: Entity<InputState>,
    edit_error: Option<String>,
    /// Why the last double-clicked cell could not be edited.
    edit_hint: Option<&'static str>,
    staged: StagedEdits,
    show_preview: bool,
    committing: bool,
    commit_status: Option<CommitStatus>,
    list_scroll: UniformListScrollHandle,
    h_scroll: ScrollHandle,
    /// The running page fetch; aborting it drops the driver future, which cancels the query.
    in_flight: Option<AbortHandle>,
    export: ExportState,
    export_dialog: Option<Entity<ExportDialog>>,
    export_dialog_events: Option<Subscription>,
    /// Focus to give back when the Export dialog closes.
    export_restore_focus: Option<FocusHandle>,
    /// Repaint or hide timer of `export` (see [`export_status::timer`]).
    export_timer: Option<Task<()>>,
    export_job: Option<AbortHandle>,
    /// The open save prompt; a second Export… waits until it is answered.
    export_prompt: Option<Task<()>>,
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for TableView {
    fn drop(&mut self) {
        if let Some(job) = self.in_flight.take() {
            job.abort();
        }
        // The export stops too; its `.part` file is removed either way.
        if let ExportState::Running { progress, .. } = &self.export {
            progress.cancel.store(true, Ordering::SeqCst);
        }
        if let Some(job) = self.export_job.take() {
            job.abort();
        }
    }
}

impl TableView {
    pub fn new(
        key: WorktreeKey,
        connection: &ConnectionConfig,
        object: String,
        inspector_only: bool,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("e.g. amount > 10 AND kind = 'x'"));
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
            filter: None,
            filter_input,
            filter_error: None,
            selected_row: None,
            editing: None,
            edit_input,
            edit_error: None,
            edit_hint: None,
            staged: StagedEdits::default(),
            show_preview: false,
            committing: false,
            commit_status: None,
            list_scroll: UniformListScrollHandle::new(),
            h_scroll: ScrollHandle::new(),
            in_flight: None,
            export: ExportState::Idle,
            export_dialog: None,
            export_dialog_events: None,
            export_restore_focus: None,
            export_timer: None,
            export_job: None,
            export_prompt: None,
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
        cx.notify();
    }

    /// Whether an export is running in this tab.
    pub fn exporting(&self) -> bool {
        self.export.running()
    }

    /// Opens the Export dialog for the shown page's filter and sort.
    pub fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.page else {
            return;
        };
        let origin = ExportOrigin::Table {
            // The driver object reference, which `source()` reads from.
            object: self.object.clone(),
            qualified: self.object.clone(),
            filter: self.filter.clone().filter(|f| !f.trim().is_empty()),
            sort: self.sort.clone(),
            total: page.result.total_count,
            page_rows: page.result.rows.len(),
            page_start: self.offset,
            staged_edits: self.staged.len(),
        };
        let model = ExportDialogModel::new(origin, self.engine, current_ui_prefs(cx).export);
        self.show_export_dialog(model, window, cx);
    }

    fn show_export_dialog(
        &mut self,
        model: ExportDialogModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.exporting() || self.export_dialog.is_some() {
            return;
        }
        let Some(page) = &self.page else {
            return;
        };
        let subtitle = format!(
            "{} · {} ({})",
            self.object,
            self.connection_name,
            engine_label(self.engine)
        );
        let (columns, rows, ddl) = (
            page.result.columns.clone(),
            &page.result.rows,
            self.export_ddl(),
        );
        let dialog =
            cx.new(|cx| ExportDialog::new(model, subtitle, columns, rows, ddl, window, cx));
        self.export_dialog_events = Some(cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &ExportDialogEvent, window, cx| match event {
                ExportDialogEvent::Confirmed(model) => {
                    this.choose_export_path(model.clone(), window, cx)
                }
                ExportDialogEvent::Cancelled => this.close_export_dialog(window, cx),
            },
        ));
        self.export_restore_focus = window.focused(cx);
        dialog.read(cx).first_focus().focus(window, cx);
        self.export_dialog = Some(dialog);
        cx.notify();
    }

    fn close_export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.export_dialog = None;
        self.export_dialog_events = None;
        if let Some(focus) = self.export_restore_focus.take() {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// CREATE TABLE text from the loaded structure.
    fn export_ddl(&self) -> Option<String> {
        match &self.schema {
            Loadable::Ready(schema) => Some(reconstruct_ddl(self.engine, schema)),
            _ => None,
        }
    }

    /// The save prompt. A chosen path closes the dialog and starts the export; a cancelled
    /// prompt leaves the dialog open.
    fn choose_export_path(
        &mut self,
        model: ExportDialogModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.export_prompt.is_some() {
            return;
        }
        let dir = current_ui_prefs(cx)
            .export_dir
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(&model.suggested_file_name()));
        self.export_prompt = Some(cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await;
            this.update_in(cx, |view, window, cx| {
                view.export_prompt = None;
                match picked {
                    Ok(Ok(Some(path))) => {
                        view.close_export_dialog(window, cx);
                        view.start_export(model, path, cx);
                    }
                    Ok(Err(err)) => {
                        view.close_export_dialog(window, cx);
                        let reason = format!("The save dialog is unavailable: {err}");
                        view.set_export(
                            ExportState::Failed {
                                rows: 0,
                                reason,
                                retry: model,
                            },
                            cx,
                        );
                    }
                    Ok(Ok(None)) | Err(_) => {}
                }
            })
            .ok();
        }));
    }

    fn start_export(&mut self, model: ExportDialogModel, path: PathBuf, cx: &mut Context<Self>) {
        if self.exporting() {
            return;
        }
        save_ui_prefs(cx, |p| p.export_dir = path.parent().map(Path::to_path_buf));
        let ddl = if model.create_table_available() && model.settings.sql.create_table {
            let Some(ddl) = self.export_ddl() else {
                let reason = "The table structure is not loaded".to_string();
                self.set_export(
                    ExportState::Failed {
                        rows: 0,
                        reason,
                        retry: model,
                    },
                    cx,
                );
                return;
            };
            Some(ddl)
        } else {
            None
        };
        let writer = model.writer(ddl);
        let progress = ExportProgress::default();
        let file_name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let (job, total) = match model.source() {
            Some(source) => {
                let manager = self.manager.clone();
                let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
                let progress = progress.clone();
                let job = self.runtime.spawn(async move {
                    let driver = manager
                        .driver(&conn)
                        .await
                        .map_err(|e| ExportError::Failed {
                            rows: 0,
                            reason: e.to_string(),
                        })?;
                    run_export(driver, db, source, writer, path, progress).await
                });
                let total = match &model.origin {
                    ExportOrigin::Table { total, .. } => *total,
                    ExportOrigin::Query { .. } => None,
                };
                (job, total)
            }
            None => {
                let Some(page) = &self.page else {
                    return;
                };
                let (columns, rows) = (page.result.columns.clone(), page.result.rows.clone());
                let total = Some(rows.len() as u64);
                let job = self
                    .runtime
                    .spawn_blocking(move || write_loaded(&columns, &rows, writer, &path));
                (job, total)
            }
        };
        self.export_job = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(result) => result,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(ExportError::Failed {
                    rows: 0,
                    reason: format!("background task failed: {e}"),
                }),
            };
            this.update(cx, |view, cx| {
                view.export_job = None;
                let state = match result {
                    Ok(summary) => ExportState::Done(summary),
                    Err(ExportError::Cancelled) => ExportState::Cancelled,
                    Err(ExportError::Failed { rows, reason }) => ExportState::Failed {
                        rows,
                        reason,
                        retry: model,
                    },
                };
                view.set_export(state, cx);
            })
            .ok();
        })
        .detach();
        let running = ExportState::Running {
            file_name,
            progress,
            total,
        };
        self.set_export(running, cx);
    }

    fn set_export(&mut self, state: ExportState, cx: &mut Context<Self>) {
        self.export_timer = export_status::timer(&state, |view: &mut Self| &mut view.export, cx);
        self.export = state;
        cx.notify();
    }

    fn cancel_export(&mut self) {
        if let ExportState::Running { progress, .. } = &self.export {
            progress.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Retry on the Failed toast: the dialog again, with the same choices.
    fn retry_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = std::mem::replace(&mut self.export, ExportState::Idle);
        self.export_timer = None;
        if let ExportState::Failed { retry, .. } = state {
            self.show_export_dialog(retry, window, cx);
        }
        cx.notify();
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
        self.schema = Loadable::Loading;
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
        Self::on_done(cx, job, |view, result, _| view.schema = result.into());
    }

    /// Fetches the page at `self.offset` with the current sort and filter, cancelling a
    /// fetch still running.
    fn load_page(&mut self, cx: &mut Context<Self>) {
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
                    view.selected_row = None;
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
        self.sort = next_sort(self.sort.as_ref(), column);
        self.offset = 0;
        self.load_page(cx);
    }

    fn go_to_offset(&mut self, offset: u64, cx: &mut Context<Self>) {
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

    fn cell_clicked(
        &mut self,
        row: usize,
        col: usize,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing == Some((row, col)) {
            return;
        }
        // Clicking elsewhere abandons an unfinished edit.
        self.editing = None;
        self.edit_error = None;
        self.edit_hint = None;
        self.selected_row = Some(row);
        if click_count >= 2 {
            self.start_edit(row, col, window, cx);
        }
        cx.notify();
    }

    fn start_edit(&mut self, row: usize, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pk) = self.editable_row_pk(row) else {
            return;
        };
        let (Some(page), Loadable::Ready(schema)) = (&self.page, &self.schema) else {
            return;
        };
        let column = &page.result.columns[col].name;
        if !column_editable(&schema.columns, column) {
            self.edit_hint = Some("Primary key columns are read-only");
            return;
        }
        let original = &page.result.rows[row][col];
        let current = self.staged.get(&pk, column).unwrap_or(original);
        let text = edit_text(current);
        self.editing = Some((row, col));
        self.edit_error = None;
        self.edit_input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
    }

    /// Enter in the cell editor: parse back to the original value's type and stage it.
    fn finish_edit(&mut self, cx: &mut Context<Self>) {
        let Some((row, col)) = self.editing else {
            return;
        };
        let text = self.edit_input.read(cx).value().to_string();
        let (Some(pk), Some(page)) = (self.editable_row_pk(row), &self.page) else {
            self.editing = None;
            cx.notify();
            return;
        };
        let column = page.result.columns[col].name.clone();
        let original = page.result.rows[row][col].clone();
        match parse_cell_input(&original, &text) {
            Ok(value) => {
                self.staged
                    .stage_against_original(pk, column, value, &original);
                self.commit_status = None;
                self.editing = None;
                self.edit_error = None;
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

    fn set_null(&mut self, row: usize, col: usize, cx: &mut Context<Self>) {
        let (Some(pk), Some(page)) = (self.editable_row_pk(row), &self.page) else {
            return;
        };
        let column = page.result.columns[col].name.clone();
        let original = page.result.rows[row][col].clone();
        self.staged
            .stage_against_original(pk, column, Value::Null, &original);
        if self.editing == Some((row, col)) {
            self.editing = None;
        }
        self.commit_status = None;
        cx.notify();
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        self.staged.discard();
        self.show_preview = false;
        self.commit_status = None;
        cx.notify();
    }

    /// Applies every staged edit in one driver transaction. On success the page reloads;
    /// on failure the edits stay staged and the error is shown.
    fn commit(&mut self, cx: &mut Context<Self>) {
        if self.committing || self.staged.is_empty() || self.edit_blocked().is_some() {
            return;
        }
        self.committing = true;
        self.editing = None;
        self.commit_status = None;
        let edits = self.staged.take();
        let count = edits.len();
        let manager = self.manager.clone();
        let (conn, db, object) = (
            self.key.connection_id.clone(),
            self.key.database.clone(),
            self.object.clone(),
        );
        let job = self.runtime.spawn(async move {
            let result = match manager.driver(&conn).await {
                Ok(driver) => driver.apply_edits(&db, &object, &edits).await,
                Err(err) => Err(err),
            };
            // The edits come back on failure so they can be staged again.
            Ok::<_, LoadError>(result.map_err(|err| (err.to_string(), edits)))
        });
        Self::on_done(cx, job, move |view, result, cx| {
            view.committing = false;
            match result {
                Ok(Ok(updated)) => {
                    view.show_preview = false;
                    view.commit_status = Some(match unmatched_edits_warning(updated, count) {
                        Some(warning) => CommitStatus::Warning(format!("Committed. {warning}")),
                        None => CommitStatus::Done(format!(
                            "Committed: {updated} row{} updated",
                            if updated == 1 { "" } else { "s" }
                        )),
                    });
                    view.load_page(cx);
                }
                Ok(Err((err, edits))) => {
                    for edit in edits {
                        view.staged
                            .stage(edit.primary_key, edit.column, edit.new_value);
                    }
                    view.commit_status =
                        Some(CommitStatus::Failed(format!("Commit failed: {err}")));
                }
                Err(err) => {
                    view.commit_status = Some(CommitStatus::Failed(format!("Commit failed: {err}")))
                }
            }
        });
        cx.notify();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let toggle = |id: &'static str, label: &'static str, mode: Mode| {
            Button::new(id)
                .label(label)
                .small()
                .ghost()
                .selected(self.mode == mode)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_mode(mode, cx)))
        };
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
                d.child(toggle("mode-data", "Data", Mode::Data))
                    .child(toggle("mode-structure", "Structure", Mode::Structure))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.object.clone()),
            )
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
            })
    }

    /// WHERE field, Apply, Refresh and the access pill. The field shrinks first, so the strip
    /// fits a narrow split; paging lives in the bottom bar.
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
                    .gap_2()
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
                        ghost_button("filter-apply", "Apply", None)
                            .flex_none()
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.apply_filter(cx)),
                            ),
                    )
                    .child(
                        ghost_button("table-refresh", "Refresh", Some(IconName::RefreshCw))
                            .flex_none()
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.load_page(cx)),
                            ),
                    )
                    .child(
                        ghost_button("table-export", "Export", Some(IconName::Download))
                            .flex_none()
                            .disabled(self.exporting() || self.page.is_none())
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_export(window, cx)
                            })),
                    )
                    .child(access_pill(self.access, cx)),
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
        let rows = uniform_list(
            "grid-rows",
            page.result.rows.len(),
            cx.processor(|this, range: Range<usize>, _window, cx| this.render_rows(range, cx)),
        );
        data_grid::frame(
            cx,
            header,
            rows,
            &page.widths,
            &self.list_scroll,
            &self.h_scroll,
        )
        .when(self.loading, |d| d.opacity(0.6))
        .into_any_element()
    }

    /// Builds only the rows in `range` (the visible ones).
    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = palette(cx);
        let Some(page) = &self.page else {
            return Vec::new();
        };
        let columns = &page.result.columns;
        let schema_columns = match &self.schema {
            Loadable::Ready(schema) => schema.columns.as_slice(),
            _ => &[],
        };
        range
            .filter_map(|r| {
                let row = page.result.rows.get(r)?;
                let pk = (!self.staged.is_empty())
                    .then(|| row_pk(schema_columns, columns, row))
                    .flatten();
                let selected = self.selected_row == Some(r);
                let cells = columns.iter().enumerate().map(|(c, column)| {
                    let staged = pk.as_ref().and_then(|pk| self.staged.get(pk, &column.name));
                    let value = staged.unwrap_or(&row[c]);
                    let cell = data_grid::body_cell(
                        p,
                        r * columns.len() + c,
                        page.widths[c],
                        value,
                        staged.is_some(),
                    )
                    .on_click(cx.listener(
                        move |this, event: &ClickEvent, window, cx| {
                            this.cell_clicked(r, c, event.click_count(), window, cx)
                        },
                    ));
                    if self.editing == Some((r, c)) {
                        cell.child(
                            div()
                                .w_full()
                                .on_action(
                                    cx.listener(|this, _: &Escape, _, cx| this.cancel_edit(cx)),
                                )
                                .child(Input::new(&self.edit_input).xsmall()),
                        )
                    } else {
                        cell.child(data_grid::cell_value(p, value, staged.is_some()))
                    }
                });
                Some(
                    data_grid::body_row(p, r, selected)
                        .children(cells)
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// Side panel listing the selected row's columns, with "Set NULL" per nullable column.
    fn render_row_detail(&self, page: &Page, r: usize, cx: &mut Context<Self>) -> Option<Div> {
        let p = palette(cx);
        let row = page.result.rows.get(r)?;
        let pk = self.editable_row_pk(r);
        let schema_columns = match &self.schema {
            Loadable::Ready(schema) => schema.columns.as_slice(),
            _ => &[],
        };
        let mono = mono_font(cx);
        let fields = page.result.columns.iter().enumerate().map(|(c, column)| {
            let staged = pk.as_ref().and_then(|pk| self.staged.get(pk, &column.name));
            let value = staged.unwrap_or(&row[c]);
            // SQLite reports `INTEGER PRIMARY KEY` as nullable; keys are never offered.
            let nullable = schema_columns
                .iter()
                .find(|s| s.name == column.name)
                .is_some_and(|s| s.nullable && !s.is_primary_key);
            let can_set_null = pk.is_some() && nullable && *value != Value::Null;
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
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(
                            div()
                                .flex_1()
                                .child(format!("ROW {}", self.offset + r as u64 + 1)),
                        )
                        .child(
                            Button::new("row-detail-close")
                                .label("×")
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.selected_row = None;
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
                        .children(fields),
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
                    .disabled(!has_prev || self.loading)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.go_to_offset(offset.saturating_sub(PAGE_SIZE as u64), cx)
                    })),
            )
            .child(
                icon_button("page-next", IconName::ChevronRight, "Next page")
                    .flex_none()
                    .disabled(!has_next || self.loading)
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
                d.child(if self.committing {
                    div().flex_none().child("Committing…")
                } else {
                    div()
                        .flex_none()
                        .text_color(rgb(p.staged_text))
                        .child(format!("{n} staged edit{}", if n == 1 { "" } else { "s" }))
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
                    primary_button("staged-commit", "Commit", None)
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
                .children(
                    self.selected_row
                        .and_then(|r| self.render_row_detail(page, r, cx)),
                )
                .into_any_element(),
            None if self.loading => empty_state(p, "Loading rows…").into_any_element(),
            None => div().into_any_element(),
        };
        let toast = export_status::render_toast(
            &self.export,
            ToastActions {
                on_retry: Box::new(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.retry_export(window, cx)),
                ),
                on_dismiss: Box::new(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.set_export(ExportState::Idle, cx)
                })),
            },
            cx,
        );
        let strip = export_status::render_strip(
            &self.export,
            cx.listener(|this, _: &ClickEvent, _, _| this.cancel_export()),
            cx,
        );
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

    fn render_structure(&self, cx: &App) -> AnyElement {
        let p = palette(cx);
        match &self.schema {
            Loadable::Loading => empty_state(p, "Loading structure…").into_any_element(),
            Loadable::Failed(err) => error_line(p, err.to_string()).into_any_element(),
            Loadable::Ready(object) => {
                schema_inspector::render(cx, self.engine, object).into_any_element()
            }
        }
    }
}

impl Render for TableView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let body = match self.mode {
            Mode::Data => self.render_data(cx).into_any_element(),
            Mode::Structure => self.render_structure(cx),
        };
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().child(body))
            .children(self.export_dialog.clone().map(export_dialog::backdrop))
    }
}

fn error_line(p: &Palette, text: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_1()
        .text_xs()
        .text_color(rgb(p.danger))
        .child(text.into())
}
