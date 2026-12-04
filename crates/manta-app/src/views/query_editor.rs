//! A Query tab: a SQL editor (Tree-sitter highlighting, completion of keywords and the
//! database's tables and columns) above the result of the last run. Ctrl+Enter (Cmd+Enter on
//! macOS) or Run executes the selection, or the whole text, through the shared execution policy
//! on the tokio runtime; Cancel drops the running query.
//!
//! Every Run and Explain is recorded in the query history (`history.db`, see
//! [`RunHistory`]). Save (Ctrl+S) names the text as a saved query, or overwrites the saved query
//! this tab edits.
//!
//! `:name` placeholders get a value field each in the Parameters strip; a run inlines the
//! values as literals before the policy check (the history keeps the text with placeholders).
//!
//! Explain (Ctrl+E) shows the plan of the selection (or the text) instead of rows; Explain
//! Analyze (Ctrl+Shift+E, PostgreSQL and MySQL) really runs it, read-only, to measure it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::DropdownButton;
use gpui_kit::component::input::{
    CompletionProvider, Editor, EditorState, Escape, Input, InputEvent, InputState, Rope,
    RopeExt as _,
};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    TextEdit,
};
use manta_app::explain::{Plan, parse_plan, run_explain, strip_explain, supports_analyze};
use manta_app::export::dialog::ExportOrigin;
use manta_app::fk_nav::{FkTarget, PeekSet, PeekState, fk_target, origin_key};
use manta_app::form::engine_label;
use manta_app::grid_copy::{CopyFormat, format_cell, format_in_list, format_rows};
use manta_app::history::{
    DRAWER_MIN_PX, EDITOR_MIN_PX, NewRun, Outcome, Source, TabStart, explain_source, share_at,
};
use manta_app::query::{
    QueryRun, RunTarget, SQL_FILE_MAX_BYTES, ScriptRun, exportable, read_sql_file,
    resolve_run_target, run_query, run_script, run_target_text,
};
use manta_app::query_params::{bind_params, param_names};
use manta_app::sql_complete::{CompletionSchema, SuggestionKind, complete_sql};
use manta_app::sql_format::format_sql;
use manta_app::sql_spans::split_statements_with_spans;
use manta_app::state::now_ms;
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{focus_on_press, ghost_button, primary_button};
use manta_app::ui::shortcuts::{
    CloseOverlay, ExplainAnalyzeQuery, ExplainQuery, FormatQuery, OpenSqlFile, QUERY_VIEW,
    RunAllQueries, RunQuery, SaveQuery, SaveQueryToFile, ToggleHistory,
};
use manta_app::ui::theme_runtime::{current_ui_prefs, mono_font, palette};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{
    ColumnInfo, DriverProvider as _, ObjectSchema, PageRequest, QueryResult, Value,
};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::Services;
use crate::library::Library;
use crate::run_history::RunHistory;
use crate::views::data_grid::{self, WheelGlide, column_widths};
use crate::views::er_diagram::helpers::atomic_write_bytes;
use crate::views::export_controller::{ExportController, ExportSource};
use crate::views::fk_peek;
use crate::views::history_drawer::{DrawerEvent, HistoryDrawer};
use crate::views::plan_panel::{PlanCopied, PlanPanel};
use crate::views::tabular_grid::OpenJump;

const RUN_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘↩"
} else {
    "Ctrl+Enter"
};

const SAVE_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘S"
} else {
    "Ctrl+S"
};

const RUN_ALL_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘⇧↩"
} else {
    "Ctrl+Shift+Enter"
};

const FORMAT_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘⇧L"
} else {
    "Ctrl+Shift+L"
};

/// The editor text changed; the shell stores it as the tab's draft.
pub struct DraftChanged(pub String);

/// The tab's text was saved as a new saved query; the shell links the tab to it.
pub struct LinkedSaved {
    pub id: String,
    pub name: String,
}

/// Open a new Query tab of this database with this SQL and start `start` there (from the
/// History drawer).
pub struct OpenQueryTab {
    pub sql: String,
    pub start: Option<TabStart>,
    /// The `.sql` file the new tab saves to.
    pub file: Option<PathBuf>,
}

/// The tab now saves to this `.sql` file; the shell titles the tab after it.
pub struct FileLinked(pub PathBuf);

/// The app-wide stores every Query tab uses: saved queries and the run history.
pub struct QueryStores {
    pub library: Entity<Library>,
    pub history: Entity<RunHistory>,
}

/// What a Query tab view starts from: the tab's draft, the saved query it edits and the
/// database's structured schema for context-aware completion.
pub struct QuerySeed {
    pub draft: String,
    pub saved: Option<String>,
    pub schema: CompletionSchema,
    /// What the tab does once it opens (a run reused from the History drawer).
    pub start: Option<TabStart>,
    /// The `.sql` file the tab saves to.
    pub file: Option<PathBuf>,
}

/// Structured schema of the worktree, shared with the completion provider.
type SharedSchema = Rc<RefCell<CompletionSchema>>;

struct SqlCompletion {
    schema: SharedSchema,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn lsp_kind(kind: SuggestionKind) -> CompletionItemKind {
    match kind {
        SuggestionKind::Column => CompletionItemKind::FIELD,
        SuggestionKind::Table => CompletionItemKind::CLASS,
        SuggestionKind::View | SuggestionKind::Cte => CompletionItemKind::INTERFACE,
        SuggestionKind::Schema => CompletionItemKind::MODULE,
        SuggestionKind::Keyword => CompletionItemKind::KEYWORD,
        SuggestionKind::Function => CompletionItemKind::FUNCTION,
    }
}

impl CompletionProvider for SqlCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let full_sql = text.to_string();
        let prefix_len: usize = text
            .chars_at(offset)
            .reversed()
            .take_while(|c| is_word(*c))
            .map(char::len_utf8)
            .sum();
        let replace_start = offset.saturating_sub(prefix_len);
        let edit_range = lsp_types::Range::new(
            text.offset_to_position(replace_start),
            text.offset_to_position(offset),
        );
        let items = complete_sql(&self.schema.borrow(), &full_sql, offset)
            .into_iter()
            .map(|s| CompletionItem {
                label: s.label.clone(),
                kind: Some(lsp_kind(s.kind)),
                detail: s.detail,
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: edit_range,
                    new_text: s.label,
                })),
                ..Default::default()
            })
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        new_text == "." || (!new_text.is_empty() && new_text.chars().all(is_word))
    }
}

/// A run or Explain under way, recorded in the history when it ends.
struct PendingRecord {
    /// The text as written (placeholders included).
    sql: String,
    source: Source,
    at_ms: u64,
    started: Instant,
}

pub struct QueryView {
    key: WorktreeKey,
    /// The connection's name, recorded with each run.
    connection_name: String,
    engine: EngineKind,
    access: AccessMode,
    editor: Entity<EditorState>,
    schema: SharedSchema,
    /// The running query; aborting it drops the driver future, which cancels the query.
    running: Option<AbortHandle>,
    /// Bumped by every run and cancel, so a stale result never replaces a newer one.
    generation: u64,
    /// Outcome line: `N rows · X ms`, `N rows affected · X ms` or `Cancelled`.
    status: Option<String>,
    error: Option<String>,
    /// Rows of the last read, with their column widths.
    rows: Option<(QueryResult, Vec<Pixels>)>,
    /// The bound SQL of the read result in `rows` (what Export → All rows runs again).
    shown_sql: Option<String>,
    /// The last Explain's plan (shown instead of rows), with its copy notice subscription.
    plan: Option<(Entity<PlanPanel>, Subscription)>,
    list_scroll: UniformListScrollHandle,
    wheel: WheelGlide,
    h_scroll: ScrollHandle,
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    library: Entity<Library>,
    history: Entity<RunHistory>,
    pending_record: Option<PendingRecord>,
    /// The History drawer, created the first time it opens and kept for the tab's life.
    drawer: Option<(Entity<HistoryDrawer>, Subscription)>,
    /// The drawer is shown (in place of the results).
    drawer_open: bool,
    /// Bounds of the editor + drawer area, captured while painting (for the drag handle).
    body_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The drawer's top edge is being dragged.
    dragging: bool,
    /// Id of the saved query this tab edits.
    saved: Option<String>,
    /// The `.sql` file this tab saves to (Save writes it instead of the saved queries).
    file: Option<PathBuf>,
    /// The name field shown by Save in an unlinked tab, with its subscription.
    naming: Option<(Entity<InputState>, Subscription)>,
    name_error: Option<String>,
    /// Placeholder names of the editor text, in order of first use.
    params: Vec<String>,
    /// A value field per placeholder name seen so far (kept when a name disappears, so its
    /// value comes back with it).
    param_inputs: HashMap<String, (Entity<InputState>, Subscription)>,
    export: ExportController<Self>,
    /// Lazily loaded schemas of the current result's origin tables, keyed by object ref.
    origin_schemas: HashMap<String, ObjectSchema>,
    origin_task: Option<AbortHandle>,
    peeks: PeekSet,
    peek_task: Option<AbortHandle>,
    popover: Option<((usize, usize), FkTarget)>,
    popover_scroll: Option<(Pixels, Pixels)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DraftChanged> for QueryView {}
impl EventEmitter<LinkedSaved> for QueryView {}
impl EventEmitter<OpenQueryTab> for QueryView {}
impl EventEmitter<FileLinked> for QueryView {}
impl EventEmitter<OpenJump> for QueryView {}

impl Drop for QueryView {
    fn drop(&mut self) {
        if let Some(job) = self.running.take() {
            job.abort();
        }
        if let Some(job) = self.origin_task.take() {
            job.abort();
        }
        if let Some(job) = self.peek_task.take() {
            job.abort();
        }
    }
}

impl QueryView {
    pub fn new(
        key: WorktreeKey,
        connection: &ConnectionConfig,
        seed: QuerySeed,
        stores: QueryStores,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let QueryStores { library, history } = stores;
        let schema: SharedSchema = Rc::new(RefCell::new(seed.schema));
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .default_value(seed.draft);
            editor.lsp_mut().completion_provider = Some(Rc::new(SqlCompletion {
                schema: schema.clone(),
            }));
            editor
        });
        // Views are created while the shell renders; focus once that frame is done.
        let focus = editor.downgrade();
        window.defer(cx, move |window, cx| {
            focus.update(cx, |editor, cx| editor.focus(window, cx)).ok();
        });
        if let Some(start) = seed.start {
            let this = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                this.update(cx, |view, cx| match start {
                    TabStart::Run => view.run(cx),
                    TabStart::Explain => view.explain(false, cx),
                    TabStart::ExplainAnalyze => view.explain(true, cx),
                    TabStart::Name => view.start_naming(window, cx),
                })
                .ok();
            });
        }
        let subscriptions = vec![cx.subscribe_in(
            &editor,
            window,
            |this: &mut Self, editor, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    cx.emit(DraftChanged(editor.read(cx).value().to_string()));
                    this.sync_params(window, cx);
                }
                InputEvent::PressEnter {
                    secondary: true,
                    shift: false,
                } => this.run(cx),
                _ => {}
            },
        )];
        let mut view = Self {
            key,
            connection_name: connection.name.clone(),
            engine: connection.engine,
            access: connection.access_mode,
            editor,
            schema,
            running: None,
            generation: 0,
            status: None,
            error: None,
            rows: None,
            shown_sql: None,
            plan: None,
            list_scroll: UniformListScrollHandle::new(),
            wheel: WheelGlide::default(),
            h_scroll: ScrollHandle::new(),
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            library,
            drawer_open: history.read(cx).open_by_default(),
            history,
            pending_record: None,
            drawer: None,
            body_bounds: Rc::default(),
            dragging: false,
            saved: seed.saved,
            file: seed.file,
            naming: None,
            name_error: None,
            params: Vec::new(),
            param_inputs: HashMap::new(),
            export: ExportController::new(|view: &mut Self| &mut view.export, Self::export_source),
            origin_schemas: HashMap::new(),
            origin_task: None,
            peeks: PeekSet::default(),
            peek_task: None,
            popover: None,
            popover_scroll: None,
            _subscriptions: subscriptions,
        };
        view.sync_params(window, cx);
        if view.drawer_open {
            // A drawer open at startup leaves focus in the editor.
            view.show_drawer(false, window, cx);
        }
        view
    }

    /// Re-reads the placeholders of the editor text, adding a value field for each new name.
    fn sync_params(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names = param_names(self.engine, &self.editor.read(cx).value());
        for name in &names {
            if self.param_inputs.contains_key(name) {
                continue;
            }
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("value"));
            let subscription =
                cx.subscribe(&input, |this: &mut Self, _, event: &InputEvent, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.run(cx);
                    }
                });
            self.param_inputs
                .insert(name.clone(), (input, subscription));
        }
        if names != self.params {
            self.params = names;
            cx.notify();
        }
    }

    /// After saved query `id` was deleted: this tab keeps its text but no longer saves to it.
    pub fn unlink(&mut self, id: &str) {
        if self.saved.as_deref() == Some(id) {
            self.saved = None;
        }
    }

    /// Takes the edited connection's access mode, which the next run is checked against (the
    /// engine never changes on edit).
    pub fn set_connection(&mut self, connection: &ConnectionConfig, cx: &mut Context<Self>) {
        self.access = connection.access_mode;
        self.connection_name = connection.name.clone();
        cx.notify();
    }

    /// Whether an export is running in this tab.
    pub fn exporting(&self) -> bool {
        self.export.running()
    }

    /// Whether the Export button is enabled: an exportable read result, no run, plan or
    /// export under way.
    pub fn can_export(&self) -> bool {
        !self.exporting()
            && self.plan.is_none()
            && self.running.is_none()
            && self.export_sql().is_some()
    }

    /// Opens the Export dialog for the result shown.
    pub fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.export_source();
        self.export.open(source, window, cx);
    }

    /// The bound SQL of the tabular result shown, when the policy still takes it as a read.
    fn export_sql(&self) -> Option<&str> {
        let sql = self.shown_sql.as_deref()?;
        let tabular = self
            .rows
            .as_ref()
            .is_some_and(|(result, _)| !result.columns.is_empty());
        (tabular && exportable(self.engine, self.access, sql)).then_some(sql)
    }

    /// What the Export dialog exports: the result shown, and its SQL to run again for All rows.
    /// `None` while a plan shows or a run is under way.
    fn export_source(&self) -> Option<ExportSource> {
        if self.plan.is_some() || self.running.is_some() {
            return None;
        }
        let sql = self.export_sql()?.to_string();
        let (result, _) = self.rows.as_ref()?;
        Some(ExportSource {
            origin: ExportOrigin::Query {
                sql,
                shown_rows: result.rows.len(),
                truncated: result.truncated,
            },
            engine: self.engine,
            subtitle: format!(
                "{} · {} ({})",
                self.key.database,
                self.connection_name,
                engine_label(self.engine)
            ),
            columns: result.columns.clone(),
            rows: result.rows.clone(),
            structure: None,
            manager: self.manager.clone(),
            connection_id: self.key.connection_id.clone(),
            database: self.key.database.clone(),
            runtime: self.runtime.clone(),
        })
    }

    /// Replaces the structured schema offered by context-aware completion.
    pub fn set_schema(&mut self, schema: CompletionSchema) {
        *self.schema.borrow_mut() = schema;
    }

    /// Collects current parameter values from the Parameters strip.
    fn param_values(&self, cx: &Context<Self>) -> HashMap<String, String> {
        self.param_inputs
            .iter()
            .map(|(name, (input, _))| (name.clone(), input.read(cx).value().to_string()))
            .collect()
    }

    /// The text to run (selection, or the single statement at cursor) and that text with its
    /// parameters bound. `None` when there is nothing to run, or after showing why parameters
    /// failed to bind.
    fn bound_text(&mut self, cx: &mut Context<Self>) -> Option<(String, String)> {
        let editor = self.editor.read(cx);
        let text = run_target_text(
            self.engine,
            &editor.value(),
            &editor.selected_value(),
            editor.cursor(),
        )?;
        let values = self.param_values(cx);
        match bind_params(self.engine, &text, |name| {
            values.get(name).map(String::as_str)
        }) {
            Ok(sql) => Some((text, sql)),
            Err(err) => {
                self.status = None;
                self.error = Some(err);
                // The error shows where the results are, under the drawer.
                self.hide_drawer_for_result(cx);
                cx.notify();
                None
            }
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
            self.peeks.clear();
            if let Some(job) = self.peek_task.take() {
                job.abort();
            }
            cx.notify();
        }
    }

    fn open_popover(&mut self, r: usize, c: usize, target: FkTarget, cx: &mut Context<Self>) {
        if let Some(job) = self.peek_task.take() {
            job.abort();
        }
        self.popover = Some(((r, c), target.clone()));
        self.popover_scroll = Some(self.scroll_offsets());
        let gen_id = self.peeks.open(0);
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let request = PageRequest {
            object: target.object,
            limit: 1,
            offset: 0,
            sort: Vec::new(),
            filter: Some(target.filter),
            include_row_id: false,
        };
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            driver.fetch_page(&db, request).await
        });
        self.peek_task = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(result) => result.map_err(|e| e.to_string()),
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(format!("background task failed: {e}")),
            };
            this.update(cx, |view, cx| {
                view.peeks.finish(0, gen_id, result);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn load_origin_schemas(
        &mut self,
        columns: &[ColumnInfo],
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let mut tables: Vec<String> = columns
            .iter()
            .filter_map(|c| c.origin.as_ref())
            .filter(|o| o.database.as_deref().is_none_or(|d| d == self.key.database))
            .map(|o| o.table.clone())
            .collect();
        tables.sort();
        tables.dedup();
        if tables.is_empty() {
            return;
        }
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let job = self.runtime.spawn(async move {
            let Ok(driver) = manager.driver(&conn).await else {
                return Vec::new();
            };
            let mut loaded = Vec::new();
            for table in tables {
                if let Ok(summary) = driver.get_schema(&db, Some(&table)).await
                    && let Some(obj) = summary.objects.into_iter().next()
                {
                    loaded.push((table, obj));
                }
            }
            loaded
        });
        self.origin_task = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let Ok(loaded) = job.await else {
                return;
            };
            this.update(cx, |view, cx| {
                if view.generation != generation {
                    return;
                }
                view.origin_task = None;
                for (table, schema) in loaded {
                    view.origin_schemas.insert(table, schema);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Clears the last outcome before a new run or explain and hides the History drawer, so the
    /// result shows (the drawer's open state is not remembered for this); returns the generation.
    fn start(&mut self, cx: &mut Context<Self>) -> u64 {
        self.hide_drawer_for_result(cx);
        self.generation += 1;
        self.status = None;
        self.error = None;
        self.rows = None;
        self.shown_sql = None;
        self.plan = None;
        self.origin_schemas.clear();
        if let Some(job) = self.origin_task.take() {
            job.abort();
        }
        self.popover = None;
        self.popover_scroll = None;
        self.peeks.clear();
        if let Some(job) = self.peek_task.take() {
            job.abort();
        }
        self.generation
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let target = {
            let editor = self.editor.read(cx);
            resolve_run_target(
                self.engine,
                &editor.value(),
                &editor.selected_value(),
                editor.cursor(),
            )
        };
        let Some(target) = target else {
            return;
        };
        match target {
            RunTarget::Script { raw, statements } => {
                self.execute_script_statements(raw, statements, cx);
            }
            RunTarget::Single(text) => {
                let values = self.param_values(cx);
                let sql = match bind_params(self.engine, &text, |name| {
                    values.get(name).map(String::as_str)
                }) {
                    Ok(sql) => sql,
                    Err(err) => {
                        self.status = None;
                        self.error = Some(err);
                        self.hide_drawer_for_result(cx);
                        cx.notify();
                        return;
                    }
                };
                let generation = self.start(cx);
                // The history keeps the text as written, placeholders included.
                self.pending_record = Some(PendingRecord {
                    sql: text,
                    source: Source::Query,
                    at_ms: now_ms(),
                    started: Instant::now(),
                });
                let manager = self.manager.clone();
                let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
                let (engine, access) = (self.engine, self.access);
                let shown_sql = sql.clone();
                let job = self.runtime.spawn(async move {
                    let driver = manager.driver(&conn).await?;
                    run_query(&*driver, engine, access, &db, &sql).await
                });
                self.running = Some(job.abort_handle());
                cx.spawn(async move |this, cx| {
                    let result = match job.await {
                        Ok(result) => result.map_err(|e| e.to_string()),
                        Err(e) if e.is_cancelled() => return,
                        Err(e) => Err(format!("background task failed: {e}")),
                    };
                    this.update(cx, |view, cx| {
                        if view.generation != generation {
                            return;
                        }
                        view.running = None;
                        view.finish(result, shown_sql, cx);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
                cx.notify();
            }
        }
    }

    /// Runs every statement in the editor sequentially through `run_script`.
    fn run_all(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let full_text = self.editor.read(cx).value().to_string();
        let spans = split_statements_with_spans(self.engine, &full_text);
        if spans.is_empty() {
            return;
        }
        let statements: Vec<String> = spans.into_iter().map(|s| s.sql).collect();
        self.execute_script_statements(full_text, statements, cx);
    }

    fn execute_script_statements(
        &mut self,
        raw_sql: String,
        statements: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let values = self.param_values(cx);
        let mut bound_stmts = Vec::with_capacity(statements.len());
        for stmt in &statements {
            match bind_params(self.engine, stmt, |name| {
                values.get(name).map(String::as_str)
            }) {
                Ok(sql) => bound_stmts.push(sql),
                Err(err) => {
                    self.status = None;
                    self.error = Some(err);
                    self.hide_drawer_for_result(cx);
                    cx.notify();
                    return;
                }
            }
        }
        let generation = self.start(cx);
        self.pending_record = Some(PendingRecord {
            sql: raw_sql,
            source: Source::Query,
            at_ms: now_ms(),
            started: Instant::now(),
        });
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let (engine, access) = (self.engine, self.access);
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            run_script(&*driver, engine, access, &db, &bound_stmts).await
        });
        self.running = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(result) => result.map_err(|e| e.to_string()),
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(format!("background task failed: {e}")),
            };
            this.update(cx, |view, cx| {
                if view.generation != generation {
                    return;
                }
                view.running = None;
                view.finish_script(result, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish_script(&mut self, result: Result<ScriptRun, String>, cx: &mut Context<Self>) {
        let (outcome, duration_ms) = match &result {
            Ok(run) if !run.write => (
                Outcome::Rows(run.last_result.as_ref().map_or(0, |r| r.rows.len() as u64)),
                Some(run.execution_time_ms),
            ),
            Ok(run) => (
                Outcome::Affected(run.total_rows_affected),
                Some(run.execution_time_ms),
            ),
            Err(err) => (Outcome::Error(err.clone()), None),
        };
        self.record(outcome, duration_ms, cx);
        match result {
            Ok(run) => {
                self.status = Some(run.summary());
                if let Some(last) = run.last_result {
                    let widths = column_widths(&last);
                    let generation = self.generation;
                    self.load_origin_schemas(&last.columns, generation, cx);
                    self.rows = Some((last, widths));
                    self.shown_sql = run.export_sql;
                    self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
            }
            Err(err) => self.error = Some(err),
        }
    }

    /// Formats the selected SQL range (if non-empty) or the entire editor buffer in place.
    fn format_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let (selected, full) = {
            let ed = self.editor.read(cx);
            (ed.selected_value().to_string(), ed.value().to_string())
        };
        if !selected.trim().is_empty() {
            let formatted = format_sql(self.engine, &selected);
            if formatted != selected {
                self.editor.update(cx, |editor, cx| {
                    editor.replace(formatted, window, cx);
                });
                let updated = self.editor.read(cx).value().to_string();
                self.sync_params(window, cx);
                cx.emit(DraftChanged(updated));
                cx.notify();
            }
        } else if !full.trim().is_empty() {
            let formatted = format_sql(self.engine, &full);
            if formatted != full {
                self.editor.update(cx, |editor, cx| {
                    editor.replace_all(formatted.clone(), window, cx);
                });
                self.sync_params(window, cx);
                cx.emit(DraftChanged(formatted));
                cx.notify();
            }
        }
    }

    /// Shows the plan of the text to run; `analyze` measures it where the engine can (see
    /// [`supports_analyze`]).
    fn explain(&mut self, analyze: bool, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let Some((text, bound)) = self.bound_text(cx) else {
            return;
        };
        // Text already written as `EXPLAIN …`: explain the statement after the prefix, with
        // ANALYZE when the prefix asked for it.
        let (sql, analyze) = match strip_explain(&bound) {
            Some((statement, asked)) => (statement.to_string(), analyze || asked),
            None => (bound, analyze),
        };
        let generation = self.start(cx);
        self.pending_record = Some(PendingRecord {
            sql: text,
            source: explain_source(analyze, self.engine),
            at_ms: now_ms(),
            started: Instant::now(),
        });
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let (engine, access) = (self.engine, self.access);
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await.map_err(|e| e.to_string())?;
            run_explain(&*driver, engine, access, &db, &sql, analyze).await
        });
        self.running = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(result) => result,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(format!("background task failed: {e}")),
            };
            this.update(cx, |view, cx| {
                if view.generation != generation {
                    return;
                }
                view.running = None;
                let outcome = match &result {
                    Ok(_) => Outcome::Plan,
                    Err(err) => Outcome::Error(err.clone()),
                };
                view.record(outcome, None, cx);
                match result {
                    Ok(plan) => view.show_plan(plan, cx),
                    Err(err) => view.error = Some(err),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Before a run or Explain replaces the plan panel or hides the History drawer: if keyboard
    /// focus is in one of them, move it to the editor, so focus never ends up outside the tab
    /// (where its shortcuts stop working).
    fn reclaim_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let in_panel = self
            .plan
            .as_ref()
            .is_some_and(|(panel, _)| panel.read(cx).has_focus(window, cx));
        let in_drawer = self
            .drawer
            .as_ref()
            .is_some_and(|(drawer, _)| drawer.read(cx).has_focus(window, cx));
        if in_panel || in_drawer {
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    /// Shows `plan` in a fresh panel (no selection, default zoom); Copy there reports here.
    fn show_plan(&mut self, plan: Plan, cx: &mut Context<Self>) {
        let panel = cx.new(|cx| PlanPanel::new(plan, cx));
        let copied = cx.subscribe(&panel, |this, _, _: &PlanCopied, cx| {
            this.status = Some("Plan copied".into());
            cx.notify();
        });
        self.plan = Some((panel, copied));
    }

    /// Records the pending run with how it ended; `duration_ms` is the driver's measure, else the
    /// time since it started.
    fn record(&mut self, outcome: Outcome, duration_ms: Option<u64>, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_record.take() else {
            return;
        };
        let run = NewRun {
            connection_id: self.key.connection_id.clone(),
            connection_name: self.connection_name.clone(),
            database: self.key.database.clone(),
            source: pending.source,
            sql: pending.sql,
            at_ms: pending.at_ms,
            duration_ms: duration_ms
                .unwrap_or_else(|| pending.started.elapsed().as_millis() as u64),
            outcome,
        };
        self.history
            .update(cx, |history, cx| history.record(run, cx));
    }

    /// Shows how the run of `sql` (parameters bound) ended.
    fn finish(&mut self, result: Result<QueryRun, String>, sql: String, cx: &mut Context<Self>) {
        let explained = self
            .pending_record
            .as_ref()
            .is_some_and(|pending| strip_explain(&pending.sql).is_some());
        let (outcome, duration_ms) = match &result {
            Ok(run) if run.write => (
                Outcome::Affected(run.result.rows_affected),
                Some(run.result.execution_time_ms),
            ),
            Ok(run) => (
                Outcome::Rows(run.result.rows.len() as u64),
                Some(run.result.execution_time_ms),
            ),
            Err(err) => (Outcome::Error(err.clone()), None),
        };
        self.record(outcome, duration_ms, cx);
        match result {
            Ok(run) => {
                self.status = Some(run.summary());
                if !run.write {
                    // An `EXPLAIN …` the user wrote shows as a plan when its output reads as one.
                    if explained && let Ok(plan) = parse_plan(self.engine, &run.result) {
                        self.show_plan(plan, cx);
                    }
                    let widths = column_widths(&run.result);
                    let generation = self.generation;
                    self.load_origin_schemas(&run.result.columns, generation, cx);
                    self.rows = Some((run.result, widths));
                    self.shown_sql = Some(sql);
                    self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
            }
            Err(err) => self.error = Some(err),
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.running.take() {
            job.abort();
            self.generation += 1;
            // A cancelled run is in the history too (often the slow one to come back to).
            self.record(Outcome::Error("Cancelled".into()), None, cx);
            self.status = Some("Cancelled".into());
            cx.notify();
        }
    }

    /// Save: overwrites the saved query this tab edits, or asks for a name.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_some() {
            return self.confirm_name(window, cx);
        }
        if let Some(path) = self.file.clone() {
            return self.write_file(path, cx);
        }
        let sql = self.editor.read(cx).value().to_string();
        if let Some(id) = self.saved.clone() {
            let key = self.key.clone();
            let name = self.library.update(cx, |library, cx| {
                library.change(cx, |l| {
                    l.update_sql(&key, &id, &sql, now_ms())
                        .then(|| l.saved_query(&key, &id).map(|q| q.name.clone()))
                        .flatten()
                })
            });
            if let Some(name) = name {
                self.status = Some(format!("Saved “{name}”"));
                cx.notify();
                return;
            }
            // Deleted meanwhile: save it anew.
            self.saved = None;
        }
        self.start_naming(window, cx);
    }

    /// Writes the editor text to `path` and makes it the file this tab saves to.
    fn write_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let sql = self.editor.read(cx).value().to_string();
        let name = file_label(&path);
        match atomic_write_bytes(&path, sql.as_bytes()) {
            Ok(()) => {
                self.error = None;
                self.status = Some(format!("Saved to {name}"));
                if self.file.as_ref() != Some(&path) {
                    self.file = Some(path.clone());
                    cx.emit(FileLinked(path));
                }
            }
            Err(err) => self.error = Some(format!("Could not save {name}: {err}")),
        }
        cx.notify();
    }

    /// Asks where to write the editor text as a `.sql` file.
    fn save_to_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (dir, suggested) = match &self.file {
            Some(path) => (
                path.parent().map(Path::to_path_buf).unwrap_or_default(),
                file_label(path),
            ),
            None => (
                current_ui_prefs(cx)
                    .export_dir
                    .filter(|dir| dir.is_dir())
                    .or_else(dirs::document_dir)
                    .or_else(dirs::home_dir)
                    .unwrap_or_default(),
                "query.sql".to_string(),
            ),
        };
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await;
            this.update(cx, |this, cx| match picked {
                Ok(Ok(Some(path))) => this.write_file(path, cx),
                Ok(Err(err)) => {
                    this.error = Some(format!("Could not open the save dialog: {err}"));
                    cx.notify();
                }
                Ok(Ok(None)) | Err(_) => {}
            })
            .ok();
        })
        .detach();
    }

    /// Asks for a `.sql` file and opens it here when this tab is empty and unlinked, otherwise
    /// in a new Query tab.
    fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open SQL file".into()),
        });
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(err)) => {
                    this.update(cx, |this, cx| {
                        this.error = Some(format!("Could not open the file picker: {err}"));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            let read_path = path.clone();
            let read = bg
                .spawn(async move { read_sql_file(&read_path, SQL_FILE_MAX_BYTES) })
                .await;
            this.update_in(cx, |this, window, cx| match read {
                Ok(sql) => {
                    let here = this.saved.is_none()
                        && this.file.is_none()
                        && this.editor.read(cx).value().trim().is_empty();
                    if here {
                        this.load_history(sql, window, cx);
                        this.error = None;
                        this.file = Some(path.clone());
                        cx.emit(FileLinked(path));
                    } else {
                        cx.emit(OpenQueryTab {
                            sql,
                            start: None,
                            file: Some(path),
                        });
                    }
                }
                Err(err) => {
                    this.error = Some(err);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn start_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Name this query"));
            let subscription = cx.subscribe_in(
                &input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.confirm_name(window, cx),
                    InputEvent::Change => {
                        this.name_error = None;
                        cx.notify();
                    }
                    _ => {}
                },
            );
            self.naming = Some((input, subscription));
            self.name_error = None;
        }
        if let Some((input, _)) = &self.naming {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    fn confirm_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((input, _)) = &self.naming else {
            return;
        };
        let name = input.read(cx).value().trim().to_string();
        let sql = self.editor.read(cx).value().to_string();
        let key = self.key.clone();
        let saved = self.library.update(cx, |library, cx| {
            library.change(cx, |l| l.save_new(&key, &name, &sql, now_ms()))
        });
        match saved {
            Ok(id) => {
                self.saved = Some(id.clone());
                self.status = Some(format!("Saved “{name}”"));
                self.close_naming(window, cx);
                cx.emit(LinkedSaved { id, name });
            }
            Err(err) => {
                self.name_error = Some(err);
                cx.notify();
            }
        }
    }

    fn close_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.naming = None;
        self.name_error = None;
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        cx.notify();
    }

    /// Hides the History drawer so a result or an error shows in its place (not remembered as
    /// the user's choice).
    fn hide_drawer_for_result(&mut self, cx: &mut Context<Self>) {
        if self.drawer_open {
            self.drawer_open = false;
            if let Some((drawer, _)) = &self.drawer {
                drawer.update(cx, |drawer, _| drawer.hide());
            }
        }
    }

    /// Shows the History drawer (creating it the first time); `focus` moves keyboard focus into
    /// it.
    fn show_drawer(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let drawer = match &self.drawer {
            Some((drawer, _)) => drawer.clone(),
            None => {
                let drawer = cx.new(|cx| {
                    HistoryDrawer::new(
                        self.key.clone(),
                        self.engine,
                        self.history.clone(),
                        window,
                        cx,
                    )
                });
                let events = cx.subscribe_in(
                    &drawer,
                    window,
                    |this: &mut Self, _, event: &DrawerEvent, window, cx| match event {
                        DrawerEvent::Load(sql) => this.load_history(sql.clone(), window, cx),
                        DrawerEvent::Close => this.set_drawer(false, window, cx),
                        DrawerEvent::OpenTab { sql, start } => cx.emit(OpenQueryTab {
                            sql: sql.clone(),
                            start: *start,
                            file: None,
                        }),
                        DrawerEvent::Copied => {
                            this.status = Some("Query copied".into());
                            cx.notify();
                        }
                    },
                );
                self.drawer = Some((drawer.clone(), events));
                drawer
            }
        };
        self.drawer_open = true;
        drawer.update(cx, |drawer, cx| drawer.show(focus, window, cx));
        cx.notify();
    }

    /// Opens or closes the History drawer at the user's request (remembered for new tabs).
    /// Closing it gives the keyboard back to the editor.
    fn set_drawer(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if open {
            self.show_drawer(true, window, cx);
        } else {
            self.drawer_open = false;
            if let Some((drawer, _)) = &self.drawer {
                drawer.update(cx, |drawer, _| drawer.hide());
            }
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
            cx.notify();
        }
        self.history
            .update(cx, |history, cx| history.remember_open(open, cx));
    }

    /// Loads a past run into the editor, replacing its text (Ctrl+Z brings the text back).
    fn load_history(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.replace_all(sql.clone(), window, cx);
            editor.focus(window, cx);
        });
        self.sync_params(window, cx);
        cx.emit(DraftChanged(sql));
        cx.notify();
    }

    /// Drags the drawer's top edge to `y`; `done` remembers the height.
    fn drag_drawer(&mut self, y: Pixels, done: bool, cx: &mut Context<Self>) {
        let body = self.body_bounds.get();
        let share = share_at(
            y.as_f32(),
            body.origin.y.as_f32(),
            body.size.height.as_f32(),
        );
        self.history
            .update(cx, |history, cx| history.set_share(share, done, cx));
        cx.notify();
    }

    /// One value field per placeholder of the editor text; nothing without placeholders.
    fn render_params(&self, cx: &mut Context<Self>) -> Option<Div> {
        if self.params.is_empty() {
            return None;
        }
        let p = palette(cx);
        let mono = mono_font(cx);
        Some(
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap_x_3()
                .gap_y_1()
                .px_3()
                .py_1()
                .bg(rgb(p.tabbar))
                .border_b_1()
                .border_color(rgb(p.border))
                .text_xs()
                .child(div().text_color(rgb(p.muted)).child("Parameters"))
                .children(self.params.iter().filter_map(|name| {
                    let (input, _) = self.param_inputs.get(name)?;
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().font_family(mono.clone()).child(format!(":{name}")))
                            .child(div().w(px(140.)).child(Input::new(input).xsmall())),
                    )
                })),
        )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        // The menus' actions go to the editor, inside this tab's key context.
        let run_menu_target = self.editor.focus_handle(cx);
        let button: AnyElement = if self.running.is_some() {
            ghost_button("query-cancel", "Cancel", Some(IconName::Square))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)))
                .into_any_element()
        } else {
            DropdownButton::new("query-run-split")
                .button(
                    primary_button("query-run", "Run", Some(IconName::Play))
                        .tooltip(format!(
                            "Run selection or statement at cursor ({RUN_SHORTCUT})"
                        ))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.reclaim_focus(window, cx);
                            this.run(cx)
                        })),
                )
                .menu_accessibility_label("Run options")
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                    menu.action_context(run_menu_target.clone())
                        .menu(
                            format!("Run statement ({RUN_SHORTCUT})"),
                            Box::new(RunQuery),
                        )
                        .menu("Run all", Box::new(RunAllQueries))
                })
                .into_any_element()
        };
        let status = match (&self.running, &self.status) {
            (Some(_), _) => Some("Running…".to_string()),
            (None, status) => status.clone(),
        };
        let menu_target = self.editor.focus_handle(cx);
        let can_analyze = supports_analyze(self.engine);
        let explain = DropdownButton::new("query-explain")
            .button(
                ghost_button("query-explain-main", "Explain", Some(IconName::ListTree))
                    .tooltip("Show the plan (Explain ▾ for Explain Analyze)")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.reclaim_focus(window, cx);
                        this.explain(false, cx)
                    })),
            )
            .menu_accessibility_label("Explain options")
            .disabled(self.running.is_some())
            // Open to the right, under the button, not over the database column.
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                menu.action_context(menu_target.clone())
                    .menu("Explain", Box::new(ExplainQuery))
                    .menu_with_disabled(
                        "Explain Analyze",
                        Box::new(ExplainAnalyzeQuery),
                        !can_analyze,
                    )
                    .separator()
                    .label("Analyze runs the query (read-only) to measure it")
            });
        let format_btn = ghost_button("query-format", "Format", Some(IconName::BroomSparkles))
            .tooltip(format!("Format SQL ({FORMAT_SHORTCUT})"))
            .disabled(self.running.is_some())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.format_editor(window, cx)
            }));
        let save_target = self.editor.focus_handle(cx);
        let save_tooltip = match &self.file {
            Some(path) => format!("Save to {} ({SAVE_SHORTCUT})", file_label(path)),
            None => format!("Save query ({SAVE_SHORTCUT})"),
        };
        let save = DropdownButton::new("query-save-split")
            .button(
                ghost_button("query-save", "Save", Some(IconName::Save))
                    .tooltip(save_tooltip)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.save(window, cx)),
                    ),
            )
            .menu_accessibility_label("Save options")
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                menu.action_context(save_target.clone())
                    .menu("Save to File…", Box::new(SaveQueryToFile))
                    .menu("Open SQL File…", Box::new(OpenSqlFile))
            });
        let readable = self.export_sql().is_some();
        let export = ghost_button("query-export", "Export", Some(IconName::Download))
            .disabled(!self.can_export())
            .when(!readable && self.running.is_none(), |b| {
                b.tooltip("Only read results can be exported")
            })
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_export(window, cx)));
        let history = ghost_button("query-history-toggle", "History", Some(IconName::Clock))
            .tooltip(if cfg!(target_os = "macos") {
                "History (⌘Y)"
            } else {
                "History (Ctrl+Shift+H)"
            })
            .selected(self.drawer_open)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.set_drawer(!this.drawer_open, window, cx)
            }));
        let middle = match &self.naming {
            Some((input, _)) => div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                // The field's own Escape propagates here: cancel the naming.
                .on_action(
                    cx.listener(|this, _: &Escape, window, cx| this.close_naming(window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &CloseOverlay, window, cx| this.close_naming(window, cx)),
                )
                .child(div().w(px(200.)).child(Input::new(input).xsmall()))
                .child(primary_button("query-save-confirm", "Save", None).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.confirm_name(window, cx)),
                ))
                .child(ghost_button("query-save-cancel", "Cancel", None).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.close_naming(window, cx)),
                ))
                .when_some(self.name_error.clone(), |d, err| {
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(p.danger))
                            .child(err),
                    )
                }),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(rgb(p.muted))
                .child(format!(
                    "{RUN_SHORTCUT} runs selection or statement at cursor · {RUN_ALL_SHORTCUT} runs all"
                )),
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
            .text_xs()
            .child(button)
            .child(explain)
            .child(format_btn)
            .child(save)
            .child(export)
            .child(middle)
            .when_some(status, |d, status| {
                d.child(div().flex_none().text_color(rgb(p.muted)).child(status))
            })
            .child(history)
    }

    fn finish_copy(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.status = Some("Copied".into());
        cx.notify();
    }

    fn copy_result_cell(&mut self, r: usize, c: usize, cx: &mut Context<Self>) {
        let Some((result, _)) = &self.rows else {
            return;
        };
        let Some(val) = result.rows.get(r).and_then(|row| row.get(c)) else {
            return;
        };
        self.finish_copy(format_cell(val), cx);
    }

    fn copy_result_row(&mut self, r: usize, format: CopyFormat, cx: &mut Context<Self>) {
        let Some((result, _)) = &self.rows else {
            return;
        };
        let Some(row) = result.rows.get(r) else {
            return;
        };
        let table = single_origin_table(&result.columns).unwrap_or("results");
        let text = format_rows(
            format,
            self.engine,
            table,
            &result.columns,
            std::slice::from_ref(row),
        );
        self.finish_copy(text, cx);
    }

    fn copy_result_column_in_list(&mut self, c: usize, cx: &mut Context<Self>) {
        let Some((result, _)) = &self.rows else {
            return;
        };
        let values: Vec<&Value> = result.rows.iter().filter_map(|row| row.get(c)).collect();
        if values.is_empty() {
            return;
        }
        let text = format_in_list(self.engine, &values);
        self.finish_copy(text, cx);
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        if let Some((panel, _)) = &self.plan {
            return panel.clone().into_any_element();
        }
        match &self.rows {
            Some((result, _)) if result.columns.is_empty() => {
                empty_state(p, "No columns").into_any_element()
            }
            Some((result, widths)) => {
                let header = data_grid::header_row(
                    p,
                    result.columns.iter().enumerate().map(|(c, column)| {
                        data_grid::header_cell(p, c, widths[c], column, column.is_primary_key, None)
                    }),
                );
                let rows = uniform_list(
                    "query-rows",
                    result.rows.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| match &this.rows {
                        Some((result, widths)) => {
                            let mono = mono_font(cx);
                            let weak_self = cx.entity().downgrade();
                            let col_count = result.columns.len();
                            data_grid::read_only_rows_with(
                                p,
                                result,
                                widths,
                                range,
                                &this.h_scroll,
                                window,
                                |r, c, cell| {
                                    let cell_id = r * col_count + c;
                                    let target = origin_key(
                                        &result.columns,
                                        c,
                                        &this.key.database,
                                        &this.origin_schemas,
                                    )
                                    .and_then(
                                        |(fk, indices)| {
                                            let row = result.rows.get(r)?;
                                            let fk_cols: Vec<ColumnInfo> = fk
                                                .columns
                                                .iter()
                                                .map(|name| ColumnInfo {
                                                    name: name.clone(),
                                                    data_type: String::new(),
                                                    nullable: true,
                                                    is_primary_key: false,
                                                    default_value: None,
                                                    is_auto_generated: false,
                                                    origin: None,
                                                    is_generated: false,
                                                    on_update_expr: None,
                                                    enum_values: Vec::new(),
                                                })
                                                .collect();
                                            let fk_vals: Vec<Value> = indices
                                                .iter()
                                                .filter_map(|&idx| row.get(idx).cloned())
                                                .collect();
                                            fk_target(
                                                this.engine,
                                                this.access,
                                                &this.key.database,
                                                fk,
                                                &fk_cols,
                                                &fk_vals,
                                            )
                                        },
                                    );
                                    let weak_menu = weak_self.clone();
                                    let cell = if let Some(ref target) = target {
                                        let tip = target.tooltip();
                                        let arrow_target = target.clone();
                                        cell.pr(px(22.)).child(
                                            data_grid::fk_arrow(p, cell_id, tip).on_click(
                                                cx.listener(move |_, _: &ClickEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    cx.emit(OpenJump(arrow_target.clone()));
                                                }),
                                            ),
                                        )
                                    } else {
                                        cell
                                    };
                                    let menu_target = target;
                                    let cell_el: AnyElement = cell
                                        .context_menu(move |mut menu, window, cx| {
                                            if let Some(ref t) = menu_target {
                                                let pt = t.clone();
                                                let ot = t.clone();
                                                let w_preview = weak_menu.clone();
                                                let w_open = weak_menu.clone();
                                                menu = menu
                                                    .item(
                                                        PopupMenuItem::new(format!(
                                                            "Preview {} row",
                                                            pt.table
                                                        ))
                                                        .on_click(move |_, _, cx| {
                                                            w_preview
                                                                .update(cx, |this, cx| {
                                                                    this.open_popover(
                                                                        r,
                                                                        c,
                                                                        pt.clone(),
                                                                        cx,
                                                                    )
                                                                })
                                                                .ok();
                                                        }),
                                                    )
                                                    .item(
                                                        PopupMenuItem::new(format!(
                                                            "Open {} in new tab",
                                                            ot.table
                                                        ))
                                                        .on_click(move |_, _, cx| {
                                                            w_open
                                                                .update(cx, |_, cx| {
                                                                    cx.emit(OpenJump(ot.clone()))
                                                                })
                                                                .ok();
                                                        }),
                                                    )
                                                    .separator();
                                            }
                                            let w_cell = weak_menu.clone();
                                            let w_row = weak_menu.clone();
                                            let w_col_in = weak_menu.clone();
                                            menu.item(PopupMenuItem::new("Copy cell").on_click(
                                                move |_, _, cx| {
                                                    w_cell
                                                        .update(cx, |this, cx| {
                                                            this.copy_result_cell(r, c, cx)
                                                        })
                                                        .ok();
                                                },
                                            ))
                                            .submenu(
                                                "Copy row",
                                                window,
                                                cx,
                                                move |sub, _, _| {
                                                    [
                                                        ("TSV", CopyFormat::Tsv),
                                                        ("CSV", CopyFormat::Csv),
                                                        ("JSON", CopyFormat::Json),
                                                        ("Markdown", CopyFormat::Markdown),
                                                        ("SQL INSERT", CopyFormat::SqlInsert),
                                                        ("SQL UPDATE", CopyFormat::SqlUpdate),
                                                    ]
                                                    .into_iter()
                                                    .fold(sub, |sub, (label, fmt)| {
                                                        let w = w_row.clone();
                                                        sub.item(
                                                            PopupMenuItem::new(label).on_click(
                                                                move |_, _, cx| {
                                                                    w.update(cx, |this, cx| {
                                                                        this.copy_result_row(
                                                                            r, fmt, cx,
                                                                        )
                                                                    })
                                                                    .ok();
                                                                },
                                                            ),
                                                        )
                                                    })
                                                },
                                            )
                                            .item(
                                                PopupMenuItem::new("Copy column as IN (…)")
                                                    .on_click(move |_, _, cx| {
                                                        w_col_in
                                                            .update(cx, |this, cx| {
                                                                this.copy_result_column_in_list(
                                                                    c, cx,
                                                                )
                                                            })
                                                            .ok();
                                                    }),
                                            )
                                        })
                                        .into_any_element();
                                    if let Some(((pr, pc), ref pop_target)) = this.popover
                                        && (pr, pc) == (r, c)
                                    {
                                        let state =
                                            this.peeks.get(0).unwrap_or(&PeekState::Loading);
                                        let w_close = weak_self.clone();
                                        let w_open = weak_self.clone();
                                        let open_target = pop_target.clone();
                                        Popover::new(("query-fk-peek-popover", cell_id))
                                            .anchor(Anchor::TopLeft)
                                            .open(true)
                                            .on_open_change(move |open, _, cx| {
                                                if !open {
                                                    w_close
                                                        .update(cx, |this, cx| {
                                                            this.close_popover(cx)
                                                        })
                                                        .ok();
                                                }
                                            })
                                            .trigger(fk_peek::CellAnchor(cell_el))
                                            .p_2()
                                            .child(fk_peek::peek_popover_card(
                                                p,
                                                pop_target,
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
                                },
                            )
                        }
                        None => Vec::new(),
                    }),
                );
                data_grid::frame(
                    cx,
                    header,
                    rows,
                    widths,
                    &self.list_scroll,
                    &self.h_scroll,
                    &self.wheel,
                    data_grid::RowNumberGutter::simple(result.rows.len()),
                    None,
                )
                .into_any_element()
            }
            None => div().into_any_element(),
        }
    }
}

impl Render for QueryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.popover.is_some() && self.popover_scroll != Some(self.scroll_offsets()) {
            self.popover = None;
            self.popover_scroll = None;
            self.peeks.clear();
            if let Some(job) = self.peek_task.take() {
                job.abort();
            }
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
        let p = palette(cx);
        let bounds = self.body_bounds.clone();
        let probe = canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
            .absolute()
            .size_full();
        let toast = self.export.render_toast(cx);
        let strip = self.export.render_strip(cx);
        let drawer = self
            .drawer
            .as_ref()
            .filter(|_| self.drawer_open)
            .map(|(drawer, _)| drawer.clone());
        let main = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(probe)
            .child(
                div()
                    .flex_1()
                    .min_h(px(EDITOR_MIN_PX))
                    .child(Editor::new(&self.editor).bordered(false).size_full()),
            );
        let main = match drawer {
            // The drawer takes the results' place; they stay as they were, hidden.
            Some(drawer) => main
                .child(
                    div()
                        .id("history-drawer-handle")
                        .group("history-drawer-handle")
                        .flex_none()
                        // A 7 px band to grab, drawn as a hairline that lights up on hover.
                        .h(px(7.))
                        .flex()
                        .items_center()
                        .cursor_row_resize()
                        .child(
                            div()
                                .w_full()
                                .h(px(1.))
                                .bg(rgb(p.border))
                                .group_hover("history-drawer-handle", |s| {
                                    s.h(px(2.)).bg(rgb(p.accent))
                                }),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                this.dragging = true;
                                window.prevent_default();
                                cx.stop_propagation();
                            }),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .h(relative(self.history.read(cx).share()))
                        .min_h(px(DRAWER_MIN_PX))
                        .child(drawer),
                ),
            None => main.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .when_some(self.error.clone(), |d, err| {
                        d.child(
                            div()
                                .flex_none()
                                .px_3()
                                .py_1()
                                .text_xs()
                                .text_color(rgb(p.danger))
                                .child(err),
                        )
                    })
                    .child(div().flex_1().min_h_0().child(self.render_results(cx))),
            ),
        };
        // The toast sits in the results' (or the drawer's) bottom-right corner.
        let main = main.children(toast);
        div()
            .key_context(QUERY_VIEW)
            .on_action(cx.listener(|this, _: &SaveQuery, window, cx| this.save(window, cx)))
            .on_action(
                cx.listener(|this, _: &SaveQueryToFile, window, cx| this.save_to_file(window, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenSqlFile, window, cx| this.open_file(window, cx)))
            .on_action(cx.listener(|this, _: &RunQuery, window, cx| {
                this.reclaim_focus(window, cx);
                this.run(cx)
            }))
            .on_action(cx.listener(|this, _: &RunAllQueries, window, cx| {
                this.reclaim_focus(window, cx);
                this.run_all(cx)
            }))
            .on_action(cx.listener(|this, _: &FormatQuery, window, cx| {
                this.format_editor(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ExplainQuery, window, cx| {
                this.reclaim_focus(window, cx);
                this.explain(false, cx)
            }))
            .on_action(cx.listener(|this, _: &ExplainAnalyzeQuery, window, cx| {
                this.reclaim_focus(window, cx);
                this.explain(true, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleHistory, window, cx| {
                this.set_drawer(!this.drawer_open, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                if this.popover.is_some() {
                    this.close_popover(cx);
                    this.editor
                        .update(cx, |editor, cx| editor.focus(window, cx));
                }
            }))
            // A press on the results, the gaps or the toolbar keeps typing in the editor;
            // the toolbar's buttons and fields take focus themselves.
            .on_mouse_down(
                MouseButton::Left,
                focus_on_press(self.editor.focus_handle(cx)),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if !this.dragging {
                    return;
                }
                if event.pressed_button == Some(MouseButton::Left) {
                    this.drag_drawer(event.position.y, false, cx);
                } else {
                    this.dragging = false;
                    this.drag_drawer(event.position.y, true, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    if std::mem::take(&mut this.dragging) {
                        this.drag_drawer(event.position.y, true, cx);
                    }
                }),
            )
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(self.render_toolbar(cx))
            .children(self.render_params(cx))
            .child(div().flex_1().min_h_0().flex().child(main))
            // No bottom bar here: the running strip goes under the results.
            .children(strip)
            .children(self.export.render_dialog())
    }
}

/// Returns the shared origin table name when every column in `columns` comes from one table
/// (matching both database and table name so cross-database joins of identically named tables
/// do not falsely collide).
fn single_origin_table(columns: &[ColumnInfo]) -> Option<&str> {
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

/// A file's name for status lines and tab titles.
pub fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}
