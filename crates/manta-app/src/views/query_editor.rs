//! A Query tab: a SQL editor (Tree-sitter highlighting, completion of keywords and the
//! database's tables and columns) above the result of the last run. Ctrl+Enter (Cmd+Enter on
//! macOS) or Run executes the selection, or the whole text, through the shared execution policy
//! on the tokio runtime; Cancel drops the running query.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{CompletionProvider, Editor, EditorState, InputEvent, Rope};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lsp_types::{CompletionContext, CompletionItem, CompletionResponse};
use manta_app::query::{QueryRun, completions, run_query, run_text};
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{focus_on_press, ghost_button, primary_button};
use manta_app::ui::theme_runtime::palette;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{DriverProvider as _, QueryResult};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::Services;
use crate::views::data_grid::{self, column_widths};

const RUN_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘↩"
} else {
    "Ctrl+Enter"
};

/// The editor text changed; the shell stores it as the tab's draft.
pub struct DraftChanged(pub String);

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
    list_scroll: UniformListScrollHandle,
    h_scroll: ScrollHandle,
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DraftChanged> for QueryView {}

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
        draft: &str,
        names: Vec<String>,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let names: Names = Rc::new(RefCell::new(names));
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .default_value(draft.to_string());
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
        let subscriptions = vec![cx.subscribe(
            &editor,
            |this: &mut Self, editor, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    cx.emit(DraftChanged(editor.read(cx).value().to_string()));
                }
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.run(cx),
                _ => {}
            },
        )];
        Self {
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
            list_scroll: UniformListScrollHandle::new(),
            h_scroll: ScrollHandle::new(),
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            _subscriptions: subscriptions,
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
    fn run(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let editor = self.editor.read(cx);
        let Some(sql) = run_text(&editor.value(), &editor.selected_value()) else {
            return;
        };
        self.generation += 1;
        let generation = self.generation;
        self.status = None;
        self.error = None;
        self.rows = None;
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
                view.finish(result);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish(&mut self, result: Result<QueryRun, String>) {
        match result {
            Ok(run) => {
                self.status = Some(run.summary());
                if !run.write {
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
            self.status = Some("Cancelled".into());
            cx.notify();
        }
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
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(p.muted))
                    .child(format!("{RUN_SHORTCUT} runs the selection, or everything")),
            )
            .when_some(status, |d, status| {
                d.child(div().flex_none().text_color(rgb(p.muted)).child(status))
            })
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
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
        div()
            // A press on the results, the gaps or the toolbar keeps typing in the editor;
            // the toolbar's buttons take focus themselves.
            .on_mouse_down(
                MouseButton::Left,
                focus_on_press(self.editor.focus_handle(cx)),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(self.render_toolbar(cx))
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
            )
    }
}
