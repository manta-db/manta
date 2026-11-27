//! A Query tab: a SQL editor (Tree-sitter highlighting, completion of keywords and the
//! database's tables and columns) above the result of the last run. Ctrl+Enter (Cmd+Enter on
//! macOS) or Run executes the selection, or the whole text, through the shared execution policy
//! on the tokio runtime; Cancel drops the running query.
//!
//! Every run is recorded in the database's history (the History column lists it; a click loads
//! a run back into the editor, undoable). Save (Ctrl+S) names the text as a saved query, or
//! overwrites the saved query this tab edits.
//!
//! `:name` placeholders get a value field each in the Parameters strip; a run inlines the
//! values as literals before the policy check (the history keeps the text with placeholders).
//!
//! Explain shows the plan of the selection (or the text) as a tree instead of rows; with
//! Analyze on (PostgreSQL, MySQL) the query really runs, read-only, to measure it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    CompletionProvider, Editor, EditorState, Escape, Input, InputEvent, InputState, Rope,
};
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lsp_types::{CompletionContext, CompletionItem, CompletionResponse};
use manta_app::explain::{
    Plan, Severity, diagram, parse_plan, run_explain, strip_explain, supports_analyze,
};
use manta_app::query::{QueryRun, completions, run_query, run_text};
use manta_app::query_library::{HistoryItem, RunOutcome, filter_history, first_line, history_meta};
use manta_app::query_params::{bind_params, param_names};
use manta_app::state::now_ms;
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{
    composite, focus_on_press, ghost_button, icon_button, primary_button, section_label,
};
use manta_app::ui::shortcuts::{CloseOverlay, QUERY_VIEW, SaveQuery};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{DriverProvider as _, QueryResult};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::Services;
use crate::library::Library;
use crate::views::data_grid::{self, column_widths};

const RUN_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘↩"
} else {
    "Ctrl+Enter"
};

/// The editor text changed; the shell stores it as the tab's draft.
pub struct DraftChanged(pub String);

/// The tab's text was saved as a new saved query; the shell links the tab to it.
pub struct LinkedSaved {
    pub id: String,
    pub name: String,
}

/// What a Query tab view starts from: the tab's draft, the saved query it edits and the
/// database's table and column names for completion.
pub struct QuerySeed {
    pub draft: String,
    pub saved: Option<String>,
    pub names: Vec<String>,
}

/// How the last plan is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PlanView {
    /// Boxes laid out as a tree, coloured by how much attention each operation deserves.
    Diagram,
    /// Indented list with every condition.
    Tree,
    /// The engine's own output.
    Raw,
}

/// Diagram geometry at 100 % zoom.
const BOX_W: f32 = 232.;
const BOX_H: f32 = 76.;
const H_GAP: f32 = 28.;
const V_GAP: f32 = 40.;
const DIAGRAM_PAD: f32 = 24.;
const ZOOM_STEP: f32 = 0.1;
const ZOOM_RANGE: (f32, f32) = (0.4, 2.0);

/// Width of the History column.
const HISTORY_WIDTH: f32 = 280.;

/// Table and column names of the worktree, shared with the completion provider.
type Names = Rc<RefCell<Vec<String>>>;

struct SqlCompletion {
    names: Names,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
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
        let mut prefix: Vec<char> = text
            .chars_at(offset)
            .reversed()
            .take_while(|c| is_word(*c))
            .collect();
        prefix.reverse();
        let prefix: String = prefix.into_iter().collect();
        let items = completions(&prefix, &self.names.borrow())
            .into_iter()
            .map(|label| CompletionItem {
                label,
                ..Default::default()
            })
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        !new_text.is_empty() && new_text.chars().all(is_word)
    }
}

pub struct QueryView {
    key: WorktreeKey,
    engine: EngineKind,
    access: AccessMode,
    editor: Entity<EditorState>,
    names: Names,
    /// The running query; aborting it drops the driver future, which cancels the query.
    running: Option<AbortHandle>,
    /// Bumped by every run and cancel, so a stale result never replaces a newer one.
    generation: u64,
    /// Outcome line: `N rows · X ms`, `N rows affected · X ms` or `Cancelled`.
    status: Option<String>,
    error: Option<String>,
    /// Rows of the last read, with their column widths.
    rows: Option<(QueryResult, Vec<Pixels>)>,
    /// The last Explain's plan (shown instead of rows).
    plan: Option<Plan>,
    /// Explain runs the query to measure it (only where [`supports_analyze`]).
    analyze: bool,
    plan_view: PlanView,
    /// Diagram zoom (1.0 = 100 %).
    plan_zoom: f32,
    list_scroll: UniformListScrollHandle,
    h_scroll: ScrollHandle,
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    library: Entity<Library>,
    /// The SQL being run and when it started, recorded in the history when it ends.
    running_sql: Option<(String, Instant)>,
    /// Id of the saved query this tab edits.
    saved: Option<String>,
    /// The name field shown by Save in an unlinked tab, with its subscription.
    naming: Option<(Entity<InputState>, Subscription)>,
    name_error: Option<String>,
    history_open: bool,
    history_filter: Entity<InputState>,
    history_scroll: UniformListScrollHandle,
    /// Placeholder names of the editor text, in order of first use.
    params: Vec<String>,
    /// A value field per placeholder name seen so far (kept when a name disappears, so its
    /// value comes back with it).
    param_inputs: HashMap<String, (Entity<InputState>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DraftChanged> for QueryView {}
impl EventEmitter<LinkedSaved> for QueryView {}

impl Drop for QueryView {
    fn drop(&mut self) {
        if let Some(job) = self.running.take() {
            job.abort();
        }
    }
}

impl QueryView {
    pub fn new(
        key: WorktreeKey,
        connection: &ConnectionConfig,
        seed: QuerySeed,
        library: Entity<Library>,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let names: Names = Rc::new(RefCell::new(seed.names));
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .default_value(seed.draft);
            editor.lsp_mut().completion_provider = Some(Rc::new(SqlCompletion {
                names: names.clone(),
            }));
            editor
        });
        // Views are created while the shell renders; focus once that frame is done.
        let focus = editor.downgrade();
        window.defer(cx, move |window, cx| {
            focus.update(cx, |editor, cx| editor.focus(window, cx)).ok();
        });
        let history_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        let subscriptions = vec![
            cx.subscribe_in(
                &editor,
                window,
                |this: &mut Self, editor, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        cx.emit(DraftChanged(editor.read(cx).value().to_string()));
                        this.sync_params(window, cx);
                    }
                    InputEvent::PressEnter {
                        secondary: true, ..
                    } => this.run(cx),
                    _ => {}
                },
            ),
            cx.subscribe(
                &history_filter,
                |this: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.history_scroll.scroll_to_item(0, ScrollStrategy::Top);
                        cx.notify();
                    }
                },
            ),
            // New runs and saves (from any tab) show up in the History column.
            cx.observe(&library, |_, _, cx| cx.notify()),
        ];
        let mut view = Self {
            key,
            engine: connection.engine,
            access: connection.access_mode,
            editor,
            names,
            running: None,
            generation: 0,
            status: None,
            error: None,
            rows: None,
            plan: None,
            analyze: false,
            plan_view: PlanView::Diagram,
            plan_zoom: 1.0,
            list_scroll: UniformListScrollHandle::new(),
            h_scroll: ScrollHandle::new(),
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            library,
            running_sql: None,
            saved: seed.saved,
            naming: None,
            name_error: None,
            history_open: false,
            history_filter,
            history_scroll: UniformListScrollHandle::new(),
            params: Vec::new(),
            param_inputs: HashMap::new(),
            _subscriptions: subscriptions,
        };
        view.sync_params(window, cx);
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
        cx.notify();
    }

    /// Replaces the table and column names offered by completion.
    pub fn set_names(&mut self, names: Vec<String>) {
        *self.names.borrow_mut() = names;
    }

    /// Runs the selection, or the whole text when nothing is selected.
    /// The text to run (selection or everything) and that text with its parameters bound.
    /// `None` when there is nothing to run, or after showing why the parameters do not bind.
    fn bound_text(&mut self, cx: &mut Context<Self>) -> Option<(String, String)> {
        let editor = self.editor.read(cx);
        let text = run_text(&editor.value(), &editor.selected_value())?;
        let values: HashMap<&str, String> = self
            .param_inputs
            .iter()
            .map(|(name, (input, _))| (name.as_str(), input.read(cx).value().to_string()))
            .collect();
        match bind_params(self.engine, &text, |name| {
            values.get(name).map(String::as_str)
        }) {
            Ok(sql) => Some((text, sql)),
            Err(err) => {
                self.status = None;
                self.error = Some(err);
                cx.notify();
                None
            }
        }
    }

    /// Clears the last outcome before a new run or explain; returns its generation.
    fn start(&mut self) -> u64 {
        self.generation += 1;
        self.status = None;
        self.error = None;
        self.rows = None;
        self.plan = None;
        self.generation
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let Some((text, sql)) = self.bound_text(cx) else {
            return;
        };
        let generation = self.start();
        // The history keeps the text as written, placeholders included.
        self.running_sql = Some((text, Instant::now()));
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let (engine, access) = (self.engine, self.access);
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
                view.finish(result, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Shows the plan of the text to run (never recorded in the history).
    fn explain(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let Some((_, bound)) = self.bound_text(cx) else {
            return;
        };
        // Text already written as `EXPLAIN …`: explain the statement after the prefix, with
        // ANALYZE when the prefix asked for it.
        let (sql, analyze) = match strip_explain(&bound) {
            Some((statement, asked)) => (statement.to_string(), self.analyze || asked),
            None => (bound, self.analyze),
        };
        let generation = self.start();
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
                match result {
                    Ok(plan) => view.plan = Some(plan),
                    Err(err) => view.error = Some(err),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn set_plan_view(&mut self, view: PlanView, cx: &mut Context<Self>) {
        self.plan_view = view;
        cx.notify();
    }

    /// Changes the diagram zoom by `delta` (0 resets it to 100 %).
    fn zoom(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.plan_zoom = if delta == 0. {
            1.
        } else {
            ((self.plan_zoom + delta) * 10.).round() / 10.
        }
        .clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
        cx.notify();
    }

    fn copy_plan(&mut self, cx: &mut Context<Self>) {
        if let Some(plan) = &self.plan {
            cx.write_to_clipboard(ClipboardItem::new_string(plan.raw.clone()));
            self.status = Some("Plan copied".into());
            cx.notify();
        }
    }

    fn toggle_analyze(&mut self, cx: &mut Context<Self>) {
        self.analyze = !self.analyze;
        cx.notify();
    }

    fn finish(&mut self, result: Result<QueryRun, String>, cx: &mut Context<Self>) {
        let explained = self
            .running_sql
            .as_ref()
            .is_some_and(|(sql, _)| strip_explain(sql).is_some());
        if let Some((sql, started)) = self.running_sql.take() {
            let (outcome, duration_ms) = match &result {
                Ok(run) if run.write => (
                    RunOutcome::Affected(run.result.rows_affected),
                    run.result.execution_time_ms,
                ),
                Ok(run) => (
                    RunOutcome::Rows(run.result.rows.len() as u64),
                    run.result.execution_time_ms,
                ),
                Err(err) => (RunOutcome::error(err), started.elapsed().as_millis() as u64),
            };
            let item = HistoryItem {
                sql,
                at_ms: now_ms(),
                duration_ms,
                outcome,
            };
            let key = self.key.clone();
            self.library.update(cx, |library, cx| {
                library.change(cx, |l| l.record_run(&key, item))
            });
        }
        match result {
            Ok(run) => {
                self.status = Some(run.summary());
                if !run.write {
                    // An `EXPLAIN …` the user wrote shows as a plan when its output reads as one.
                    if explained {
                        self.plan = parse_plan(self.engine, &run.result).ok();
                    }
                    let widths = column_widths(&run.result);
                    self.rows = Some((run.result, widths));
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
            self.running_sql = None;
            self.status = Some("Cancelled".into());
            cx.notify();
        }
    }

    /// Save: overwrites the saved query this tab edits, or asks for a name.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_some() {
            return self.confirm_name(window, cx);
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

    fn toggle_history(&mut self, cx: &mut Context<Self>) {
        self.history_open = !self.history_open;
        cx.notify();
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

    /// The History column: the database's runs, newest first, filtered by the field.
    fn render_history(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let filter = self.history_filter.read(cx).value().to_string();
        let library = self.library.read(cx).data();
        let total = library.history(&self.key).len();
        let shown = filter_history(library.history(&self.key), &filter).len();
        let list = if shown == 0 {
            empty_state(
                p,
                if total == 0 {
                    "Runs from this database show up here"
                } else {
                    "No run matches"
                },
            )
            .into_any_element()
        } else {
            uniform_list(
                "query-history",
                shown,
                cx.processor(|this, range: Range<usize>, _window, cx| this.history_rows(range, cx)),
            )
            .track_scroll(&self.history_scroll)
            .size_full()
            .into_any_element()
        };
        div()
            .flex_none()
            .w(px(HISTORY_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(p.sidebar2))
            .border_l_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .px_2()
                    .pt_2()
                    .pb_1p5()
                    .child(section_label("History", Some(total), cx))
                    .child(Input::new(&self.history_filter).xsmall()),
            )
            .child(div().flex_1().min_h_0().child(list))
    }

    fn history_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = palette(cx);
        let mono = mono_font(cx);
        let now = now_ms();
        let filter = self.history_filter.read(cx).value().to_string();
        let items = self.library.read(cx).data().history(&self.key).to_vec();
        let shown = filter_history(&items, &filter);
        shown[range.start.min(shown.len())..range.end.min(shown.len())]
            .iter()
            .map(|&i| {
                let item = &items[i];
                let failed = matches!(item.outcome, RunOutcome::Error(_));
                let meta = match &item.outcome {
                    RunOutcome::Error(msg) => format!("{} — {msg}", history_meta(item, now)),
                    _ => history_meta(item, now),
                };
                let sql = item.sql.clone();
                div()
                    .id(("history-row", i))
                    .mx_1()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.load_history(sql.clone(), window, cx);
                    }))
                    .child(
                        div()
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(px(12.))
                            .child(first_line(&item.sql).to_string()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(rgb(if failed { p.danger } else { p.muted }))
                            .child(meta),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let button = if self.running.is_some() {
            ghost_button("query-cancel", "Cancel", Some(IconName::Square))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)))
        } else {
            primary_button("query-run", "Run", Some(IconName::Play))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.run(cx)))
        };
        let status = match (&self.running, &self.status) {
            (Some(_), _) => Some("Running…".to_string()),
            (None, status) => status.clone(),
        };
        let explain = ghost_button("query-explain", "Explain", Some(IconName::ListTree))
            .disabled(self.running.is_some())
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.explain(cx)));
        let analyze = supports_analyze(self.engine).then(|| {
            Button::new("query-analyze")
                .label("Analyze")
                .xsmall()
                .ghost()
                .selected(self.analyze)
                .tooltip("Explain runs the query (read-only) to measure real times and rows")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_analyze(cx)))
        });
        let save = ghost_button("query-save", "Save", Some(IconName::Save))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save(window, cx)));
        let history = ghost_button("query-history-toggle", "History", Some(IconName::Clock))
            .selected(self.history_open)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_history(cx)));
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
                .child(format!("{RUN_SHORTCUT} runs the selection, or everything")),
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
            .children(analyze)
            .child(save)
            .child(middle)
            .when_some(status, |d, status| {
                d.child(div().flex_none().text_color(rgb(p.muted)).child(status))
            })
            .child(history)
    }

    /// The plan: a bar (Diagram / Tree / Raw, the timing summary, zoom, Copy) above the view.
    fn render_plan(&self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let tab = |id: &'static str, label: &'static str, view: PlanView| {
            Button::new(id)
                .label(label)
                .xsmall()
                .ghost()
                .selected(self.plan_view == view)
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.set_plan_view(view, cx)),
                )
        };
        let zoom = (self.plan_view == PlanView::Diagram).then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_0p5()
                .child(
                    icon_button("plan-zoom-out", IconName::ZoomOut, "Zoom out")
                        .xsmall()
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.zoom(-ZOOM_STEP, cx)),
                        ),
                )
                .child(
                    Button::new("plan-zoom-reset")
                        .label(format!("{:.0}%", self.plan_zoom * 100.))
                        .xsmall()
                        .ghost()
                        .tooltip("Reset to 100%")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom(0., cx))),
                )
                .child(
                    icon_button("plan-zoom-in", IconName::ZoomIn, "Zoom in")
                        .xsmall()
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.zoom(ZOOM_STEP, cx)),
                        ),
                )
        });
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(rgb(p.border))
            .text_xs()
            .child(tab("plan-view-diagram", "Diagram", PlanView::Diagram))
            .child(tab("plan-view-tree", "Tree", PlanView::Tree))
            .child(tab("plan-view-raw", "Raw", PlanView::Raw))
            .when_some(plan.summary.clone(), |d, summary| {
                d.child(
                    div()
                        .ml_2()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(p.muted))
                        .child(summary),
                )
            })
            .child(div().flex_1())
            .children(zoom)
            .child(
                icon_button("plan-copy", IconName::Copy, "Copy the plan")
                    .xsmall()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_plan(cx))),
            );
        let body = match self.plan_view {
            PlanView::Diagram => self.render_plan_diagram(plan, cx),
            PlanView::Tree => self.render_plan_tree(plan, cx),
            PlanView::Raw => self.render_plan_raw(plan, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn severity_color(&self, severity: Severity, cx: &App) -> u32 {
        let p = palette(cx);
        match severity {
            Severity::High => p.danger,
            Severity::Medium => p.warning,
            Severity::Low => p.success,
            Severity::Neutral => p.muted,
        }
    }

    /// Boxes in a top-down tree joined by elbow lines; each box is tinted by its severity and
    /// shows the operation, its metrics and its first condition. Scrolls both ways.
    fn render_plan_diagram(&self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let z = self.plan_zoom;
        let layout = diagram(plan, BOX_W, BOX_H, H_GAP, V_GAP);
        let at = |v: f32| px((DIAGRAM_PAD + v) * z);
        let line = |left: f32, top: f32, width: f32, height: f32| {
            div()
                .absolute()
                .left(at(left))
                .top(at(top))
                .w(px((width * z).max(1.)))
                .h(px((height * z).max(1.)))
                .bg(rgb(p.border))
        };
        let mut lines = Vec::new();
        for b in &layout.boxes {
            let Some(parent) = b.parent.map(|i| &layout.boxes[i]) else {
                continue;
            };
            let (from, to) = (parent.x + BOX_W / 2., b.x + BOX_W / 2.);
            let mid = parent.y + BOX_H + V_GAP / 2.;
            lines.push(line(from, parent.y + BOX_H, 0., V_GAP / 2.));
            lines.push(line(from.min(to), mid, (from - to).abs(), 0.));
            lines.push(line(to, mid, 0., b.y - mid));
        }
        let boxes = layout.boxes.iter().enumerate().map(|(i, b)| {
            let node = b.node;
            let color = self.severity_color(node.severity, cx);
            let share = node.weight.map(|w| format!("{:.0}%", w * 100.));
            let detail = match node.details.len() {
                0 => None,
                1 => Some(node.details[0].clone()),
                n => Some(format!("{} (+{})", node.details[0], n - 1)),
            };
            div()
                .id(("plan-box", i))
                .absolute()
                .left(at(b.x))
                .top(at(b.y))
                .w(px(BOX_W * z))
                .h(px(BOX_H * z))
                .flex()
                .flex_col()
                .gap(px(2. * z))
                .px(px(10. * z))
                .py(px(8. * z))
                .rounded(px(8. * z))
                .border_1()
                .border_color(rgb(color))
                .bg(rgb(composite(color, 0.12, p.panel)))
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6. * z))
                        .child(
                            div()
                                .flex_none()
                                .size(px(7. * z))
                                .rounded_full()
                                .bg(rgb(color)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12. * z))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(node.title.clone()),
                        )
                        .when_some(share, |d, share| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_size(px(10. * z))
                                    .text_color(rgb(color))
                                    .child(share),
                            )
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .font_family(mono.clone())
                        .text_size(px(10.5 * z))
                        .text_color(rgb(p.muted))
                        .child(node.metrics.join(" · ")),
                )
                .when_some(detail, |d, detail| {
                    d.child(
                        div()
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(px(10. * z))
                            .text_color(rgb(p.muted))
                            .child(detail),
                    )
                })
        });
        div()
            .id("plan-diagram")
            .size_full()
            .overflow_scroll()
            .child(
                div()
                    .relative()
                    .w(px((layout.width + 2. * DIAGRAM_PAD) * z))
                    .h(px((layout.height + 2. * DIAGRAM_PAD) * z))
                    .children(lines)
                    .children(boxes),
            )
            .into_any_element()
    }

    /// The engine's own output: a grid when it is a table (SQLite, MariaDB, classic MySQL),
    /// otherwise its text line by line in the monospace font.
    fn render_plan_raw(&self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        if let Some(table) = &plan.table {
            let p = palette(cx);
            let widths = column_widths(table);
            let header = data_grid::header_row(
                p,
                table.columns.iter().enumerate().map(|(c, column)| {
                    data_grid::header_cell(p, c, widths[c], column, false, None)
                }),
            );
            let rows = uniform_list(
                "plan-raw-rows",
                table.rows.len(),
                cx.processor(|this, range: Range<usize>, _window, _cx| {
                    match this.plan.as_ref().and_then(|plan| plan.table.as_ref()) {
                        Some(table) => {
                            data_grid::read_only_rows(p, table, &column_widths(table), range)
                        }
                        None => Vec::new(),
                    }
                }),
            );
            return data_grid::frame(cx, header, rows, &widths, &self.list_scroll, &self.h_scroll)
                .into_any_element();
        }
        let mono = mono_font(cx);
        div()
            .id("plan-raw")
            .size_full()
            .overflow_scroll()
            .px_3()
            .py_2()
            .font_family(mono)
            .text_size(px(12.))
            .children(
                plan.raw
                    .lines()
                    .map(|line| div().whitespace_nowrap().child(line.to_string())),
            )
            .into_any_element()
    }

    /// The plan as an indented list: each operation with its metrics, then its conditions.
    /// The operation taking the largest share of the time (or cost) is marked with its share.
    fn render_plan_tree(&self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let rows = plan.rows();
        div()
            .id("query-plan")
            .size_full()
            .overflow_y_scroll()
            .py_1()
            .text_size(px(12.))
            .children(rows.into_iter().enumerate().map(|(i, row)| {
                let node = row.node;
                let share = node
                    .weight
                    .filter(|_| row.hottest)
                    .map(|w| format!("{:.0}%", w * 100.));
                div()
                    .id(("plan-row", i))
                    .pl(px(12. + 18. * row.depth as f32))
                    .pr_3()
                    .py(px(3.))
                    .hover(|s| s.bg(rgb(p.hover)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(rgb(p.muted))
                                    .child(if row.depth == 0 { "●" } else { "↳" }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .when(row.hottest, |d| d.text_color(rgb(p.warning)))
                                    .child(node.title.clone()),
                            )
                            .when_some(share, |d, share| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px_1()
                                        .rounded(px(4.))
                                        .text_xs()
                                        .text_color(rgb(p.warning))
                                        .border_1()
                                        .border_color(rgb(p.warning))
                                        .child(share),
                                )
                            })
                            .child(div().flex_1())
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(node.metrics.join(" · ")),
                            ),
                    )
                    .children(node.details.iter().map(|detail| {
                        div()
                            .pl(px(20.))
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(px(11.))
                            .text_color(rgb(p.muted))
                            .child(detail.clone())
                    }))
            }))
            .into_any_element()
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        if let Some(plan) = &self.plan {
            return self.render_plan(plan, cx);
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
                    cx.processor(|this, range: Range<usize>, _window, _cx| match &this.rows {
                        Some((result, widths)) => {
                            data_grid::read_only_rows(p, result, widths, range)
                        }
                        None => Vec::new(),
                    }),
                );
                data_grid::frame(cx, header, rows, widths, &self.list_scroll, &self.h_scroll)
                    .into_any_element()
            }
            None => div().into_any_element(),
        }
    }
}

impl Render for QueryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(&self.editor).bordered(false).size_full()),
            )
            .child(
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
            );
        div()
            .key_context(QUERY_VIEW)
            .on_action(cx.listener(|this, _: &SaveQuery, window, cx| this.save(window, cx)))
            // A press on the results, the gaps or the toolbar keeps typing in the editor;
            // the toolbar's buttons and fields take focus themselves.
            .on_mouse_down(
                MouseButton::Left,
                focus_on_press(self.editor.focus_handle(cx)),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(self.render_toolbar(cx))
            .children(self.render_params(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(main)
                    .when(self.history_open, |d| d.child(self.render_history(cx))),
            )
    }
}
