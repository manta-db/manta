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
//! Explain (Ctrl+E) shows the plan of the selection (or the text) instead of rows; Explain
//! Analyze (Ctrl+Shift+E, PostgreSQL and MySQL) really runs it, read-only, to measure it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::DropdownButton;
use gpui_kit::component::input::{
    CompletionProvider, Editor, EditorState, Escape, Input, InputEvent, InputState, Rope,
};
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lsp_types::{CompletionContext, CompletionItem, CompletionResponse};
use manta_app::explain::{Plan, parse_plan, run_explain, strip_explain, supports_analyze};
use manta_app::query::{QueryRun, completions, run_query, run_text};
use manta_app::query_library::{HistoryItem, RunOutcome, filter_history, first_line, history_meta};
use manta_app::query_params::{bind_params, param_names};
use manta_app::state::now_ms;
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{focus_on_press, ghost_button, primary_button, section_label};
use manta_app::ui::shortcuts::{
    CloseOverlay, ExplainAnalyzeQuery, ExplainQuery, QUERY_VIEW, SaveQuery,
};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{DriverProvider as _, QueryResult};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::Services;
use crate::library::Library;
use crate::views::data_grid::{self, column_widths};
use crate::views::plan_panel::{PlanCopied, PlanPanel};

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
    /// The last Explain's plan (shown instead of rows), with its copy notice subscription.
    plan: Option<(Entity<PlanPanel>, Subscription)>,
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

    /// Shows the plan of the text to run (never recorded in the history); `analyze` measures
    /// it where the engine can (see [`supports_analyze`]).
    fn explain(&mut self, analyze: bool, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let Some((_, bound)) = self.bound_text(cx) else {
            return;
        };
        // Text already written as `EXPLAIN …`: explain the statement after the prefix, with
        // ANALYZE when the prefix asked for it.
        let (sql, analyze) = match strip_explain(&bound) {
            Some((statement, asked)) => (statement.to_string(), analyze || asked),
            None => (bound, analyze),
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

    /// Before a run or Explain replaces the plan panel: if keyboard focus is in it, move it to
    /// the editor, so focus never ends up outside the tab (where its shortcuts stop working).
    fn reclaim_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let in_panel = self
            .plan
            .as_ref()
            .is_some_and(|(panel, _)| panel.read(cx).has_focus(window, cx));
        if in_panel {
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
                    if explained && let Ok(plan) = parse_plan(self.engine, &run.result) {
                        self.show_plan(plan, cx);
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
            primary_button("query-run", "Run", Some(IconName::Play)).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    this.reclaim_focus(window, cx);
                    this.run(cx)
                },
            ))
        };
        let status = match (&self.running, &self.status) {
            (Some(_), _) => Some("Running…".to_string()),
            (None, status) => status.clone(),
        };
        // The menu's actions go to the editor, inside this tab's key context.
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
            .child(save)
            .child(middle)
            .when_some(status, |d, status| {
                d.child(div().flex_none().text_color(rgb(p.muted)).child(status))
            })
            .child(history)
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
            .on_action(cx.listener(|this, _: &ExplainQuery, window, cx| {
                this.reclaim_focus(window, cx);
                this.explain(false, cx)
            }))
            .on_action(cx.listener(|this, _: &ExplainAnalyzeQuery, window, cx| {
                this.reclaim_focus(window, cx);
                this.explain(true, cx)
            }))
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
