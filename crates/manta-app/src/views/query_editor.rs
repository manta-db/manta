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

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, popover_frame};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    CompletionProvider, DocumentRangeSemanticTokensProvider, Editor, EditorState, Enter, Escape,
    FoldRange, HighlightStyleResolver, IndentInline, Input, InputEdit, InputEvent,
    InputHighlighter, InputState, Rope, RopeExt as _,
};
use manta_app::ui::menu::{DropdownMenuExt as _, Menu, MenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, Documentation, SemanticToken, SemanticTokenType, SemanticTokens,
    SemanticTokensLegend, TextEdit,
};
use manta_app::explain::compare::{PlanHistory, PlanSnapshot};
use manta_app::explain::{Plan, parse_plan, run_explain, strip_explain};
use manta_app::export::dialog::ExportOrigin;
use manta_app::fk_nav::{FkTarget, PeekSet, PeekState, fk_target, origin_key};
use manta_app::form::engine_label;
use manta_app::grid_copy::ResultTextMode;
use manta_app::history::{NewRun, Outcome, Source, TabStart, explain_source};
use manta_app::query::{
    QueryBottomState, QueryRun, RunTarget, SQL_FILE_MAX_BYTES, ScriptResultEntry, ScriptRun,
    editor_share_at, exportable, read_sql_file, resolve_run_target, run_query_with_limit,
    run_script_with_limit, run_target_text,
};
pub use manta_app::query::QueryBottomTab;
use manta_app::document::DocumentViewMode;
use manta_app::document::table::flatten_document_page;
use manta_app::mql_complete::complete_mql;
use manta_app::query_params::{bind_params, param_names};
use manta_app::redis_complete::{RedisCursor, complete_redis, redis_tokens};
use manta_app::sql_complete::{CompletionSchema, SuggestionKind, complete_sql};
use manta_app::sql_format::format_sql;
use manta_app::sql_spans::{redis_lines, split_statements_with_spans};
use manta_app::state::now_ms;
use manta_app::ui::chrome::{
    TypeStyleExt, empty_state, partition_toolbar_actions, section_tab_item, segmented_switch,
    sub_strip_frame, ui_rem,
};
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::components::{
    focus_on_press, ghost_button, icon_button, primary_button,
};
use manta_app::ui::prefs::{EDITOR_SHARE_MAX, EDITOR_SHARE_MIN};
use manta_app::ui::shortcuts::{
    CloseOverlay, ExplainAnalyzeQuery, ExplainQuery, FormatQuery, OpenSqlFile, QUERY_VIEW,
    RunAllQueries, RunQuery, SaveQuery, SaveQueryToFile, ToggleHistory,
};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, save_ui_prefs,
};
use manta_app::ui::tokens::{GridDensity, TypeRole};
use manta_app::vim::{VimState, apply_vim_key, byte_offset_to_line_utf16_col};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{
    ColumnInfo, DataModel, DriverProvider as _, ObjectSchema, PageRequest, QueryResult, Value,
};
use manta_core::engine_spec::ClassifierKind;
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::Services;
use crate::library::Library;
use crate::run_history::RunHistory;
use crate::views::cell_inspector::CellInspector;
use crate::views::chart_panel::{ChartPanel, ChartStatusMessage};
use crate::views::keyvalue_view::KeyTabs;
use crate::views::map_panel::MapPanel;
use crate::views::data_grid::{self, COPIED_FEEDBACK_DELAY};
use crate::views::document_tree::render_readonly_bson_tree;
use crate::views::er_diagram::helpers::atomic_write_bytes;
use crate::views::HoistedModalChanged;
use crate::views::export_controller::{ExportController, ExportSource};
use crate::views::export_dialog::ExportDialog;
use crate::views::fk_peek;
use crate::views::history_drawer::{DrawerEvent, HistoryDrawer};
use crate::views::plan_panel::{PlanCopied, PlanPanel, PlanTab};
use crate::views::result_grid::{
    ResultGridHost, ResultGridState, on_cleared_result, on_new_result,
    render_columns_popover_button, render_grid_frame, render_result_status_footer,
    render_text_mode_switch, render_text_view, sync_text_view,
    single_origin_table, sync_inspector_if_needed as sync_result_inspector_if_needed,
    toggle_inspector_from_ui,
};
use crate::views::tabular_grid::{OpenJump, RequestCompactDensity, RequestInspectorToggle};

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

/// Request to send an inline AI SQL prompt (Explain / Optimize / Fix Error) to the active agent.
pub struct AskAgentSql {
    pub prompt: String,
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
    /// Where the completion of a key-value command finds key names.
    pub key_tabs: KeyTabs,
    /// What the tab does once it opens (a run reused from the History drawer).
    pub start: Option<TabStart>,
    /// The `.sql` file the tab saves to.
    pub file: Option<PathBuf>,
}

/// Structured schema of the worktree, shared with the completion provider.
type SharedSchema = Rc<RefCell<CompletionSchema>>;
/// Sampled document field names per collection, shared with MQL completion.
type SharedSampledFields = Rc<RefCell<HashMap<String, Vec<String>>>>;

fn editor_language_for_classifier(classifier: ClassifierKind) -> Option<&'static str> {
    match classifier {
        ClassifierKind::Sql => Some("sql"),
        ClassifierKind::MongoMql => Some("json"),
        ClassifierKind::RedisCli => None,
    }
}

fn code_fence_for_classifier(classifier: ClassifierKind) -> &'static str {
    match classifier {
        ClassifierKind::Sql => "sql",
        ClassifierKind::MongoMql => "javascript",
        ClassifierKind::RedisCli => "text",
    }
}

struct SqlCompletion {
    key: WorktreeKey,
    classifier: ClassifierKind,
    schema: SharedSchema,
    sampled_fields: SharedSampledFields,
    key_tabs: KeyTabs,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_completion_char(classifier: ClassifierKind, c: char) -> bool {
    match classifier {
        ClassifierKind::MongoMql => is_word(c) || c == '$',
        ClassifierKind::Sql | ClassifierKind::RedisCli => is_word(c),
    }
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

impl SqlCompletion {
    /// Takes the key names that the open key browsers of this database have loaded now.
    fn redis_items(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionTriggerKind,
        cx: &App,
    ) -> Vec<CompletionItem> {
        let full_text = text.to_string();
        let Some(cursor) = RedisCursor::at(&full_text, offset)
            .filter(|cursor| trigger == CompletionTriggerKind::INVOKED || cursor.opens_menu())
        else {
            return Vec::new();
        };
        let views: Vec<_> = self
            .key_tabs
            .borrow()
            .iter()
            .filter(|(key, _)| *key == self.key)
            .filter_map(|(_, view)| view.upgrade())
            .collect();
        let keys = views.iter().flat_map(|view| view.read(cx).loaded_keys());
        let range = lsp_types::Range::new(
            text.offset_to_position(cursor.replace.start),
            text.offset_to_position(cursor.replace.end),
        );
        let typed = &full_text[cursor.replace.start..offset];
        complete_redis(keys, &full_text, offset)
            .into_iter()
            .map(|s| CompletionItem {
                kind: Some(lsp_kind(s.kind)),
                documentation: cursor.summary(&s.label).map(|summary| {
                    // The row cuts long arguments.
                    let args = s.detail.as_ref().map(|args| format!("\n\n`{args}`"));
                    Documentation::String(format!("{summary}{}", args.unwrap_or_default()))
                }),
                detail: s.detail,
                // The menu marks as many characters at the start of the label.
                filter_text: Some(
                    if s.label.starts_with('"') && typed.starts_with(|c| c != '"' && c != '\'') {
                        format!("\"{typed}")
                    } else {
                        typed.into()
                    },
                ),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range,
                    new_text: s.label.clone(),
                })),
                label: s.label,
                ..Default::default()
            })
            .collect()
    }
}

impl CompletionProvider for SqlCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        context: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let classifier = self.classifier;
        if classifier == ClassifierKind::RedisCli {
            let items = self.redis_items(text, offset, context.trigger_kind, cx);
            return Task::ready(Ok(CompletionResponse::Array(items)));
        }
        let full_text = text.to_string();
        let prefix_len: usize = text
            .chars_at(offset)
            .reversed()
            .take_while(|c| is_completion_char(classifier, *c))
            .map(char::len_utf8)
            .sum();
        let replace_start = offset.saturating_sub(prefix_len);
        let edit_range = lsp_types::Range::new(
            text.offset_to_position(replace_start),
            text.offset_to_position(offset),
        );
        let suggestions = match classifier {
            ClassifierKind::Sql => complete_sql(&self.schema.borrow(), &full_text, offset),
            ClassifierKind::MongoMql => complete_mql(
                &self.schema.borrow(),
                &self.sampled_fields.borrow(),
                &full_text,
                offset,
            ),
            ClassifierKind::RedisCli => Vec::new(),
        };
        let items = suggestions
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
        match self.classifier {
            ClassifierKind::MongoMql => {
                new_text == "."
                    || new_text == "$"
                    || (!new_text.is_empty()
                        && new_text.chars().all(|c| is_word(c) || c == '$'))
            }
            // Any typed text, because a key can hold any character. A pasted line opens no menu.
            ClassifierKind::RedisCli => {
                new_text == " "
                    || (!new_text.is_empty() && !new_text.contains(char::is_whitespace))
            }
            ClassifierKind::Sql => {
                new_text == "." || (!new_text.is_empty() && new_text.chars().all(is_word))
            }
        }
    }
}

/// The theme's name for the colour of each kind. `RedisToken as u32` is the place in this list.
const REDIS_TOKEN_TYPES: [&str; 5] = ["keyword", "function", "type", "number", "string"];

/// The editor paints semantic tokens only on top of a highlighter, and Redis has no grammar.
struct PlainText;

impl InputHighlighter for PlainText {
    fn language(&self) -> SharedString {
        "text".into()
    }

    fn update(
        &mut self,
        _: Option<InputEdit>,
        _: &Rope,
        _: bool,
        _: &mut Window,
        _: &mut Context<EditorState>,
    ) {
    }

    fn styles(
        &self,
        range: &std::ops::Range<usize>,
        _: &dyn HighlightStyleResolver,
    ) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
        vec![(range.clone(), HighlightStyle::default())]
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

struct RedisHighlight;

impl DocumentRangeSemanticTokensProvider for RedisHighlight {
    fn legend(&self) -> SemanticTokensLegend {
        SemanticTokensLegend {
            token_types: REDIS_TOKEN_TYPES.map(SemanticTokenType::new).to_vec(),
            token_modifiers: Vec::new(),
        }
    }

    fn semantic_tokens(
        &self,
        text: &Rope,
        _: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<SemanticTokens>> {
        let text = text.clone();
        cx.background_spawn(async move {
            Ok(SemanticTokens {
                result_id: None,
                data: redis_semantic_tokens(&text.to_string()),
            })
        })
    }
}

/// Each token relative to the one before it. The editor counts in characters.
fn redis_semantic_tokens(text: &str) -> Vec<SemanticToken> {
    let mut tokens = Vec::new();
    let mut skipped_lines = 0;
    for (line, next) in redis_lines(text) {
        // Only a byte order mark stands before the first line.
        let line_start = text[..line.start].rfind('\n').map_or(0, |end| end + 1);
        let mut from = line_start;
        for (range, token) in redis_tokens(&text[line.clone()]) {
            let (start, end) = (line.start + range.start, line.start + range.end);
            tokens.push(SemanticToken {
                delta_line: std::mem::take(&mut skipped_lines),
                delta_start: text[from..start].chars().count() as u32,
                length: text[start..end].chars().count() as u32,
                token_type: token as u32,
                token_modifiers_bitset: 0,
            });
            from = start;
        }
        skipped_lines += u32::from(text[..next].ends_with('\n'));
    }
    tokens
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
    #[allow(dead_code)] // Populated by DocumentView / Shell wiring in Task 6.
    sampled_fields: SharedSampledFields,
    /// The running query; aborting it drops the driver future, which cancels the query.
    running: Option<AbortHandle>,
    /// Bumped by every run and cancel, so a stale result never replaces a newer one.
    generation: u64,
    /// Outcome line: `N rows · X ms`, `N rows affected · X ms` or `Cancelled`.
    status: Option<String>,
    /// True when `status` carries an error (renders in `p.danger` instead of `p.muted`).
    status_is_error: bool,
    /// True when the current `self.error` came from SQL execution (enables `AI → Fix Error`).
    last_error_is_query: bool,
    copied_feedback: bool,
    copied_seq: u64,
    error: Option<(QueryBottomTab, String)>,
    /// Active bottom sub-tab (`Results | Explain | History`), cached `QueryResult`, and maximize state.
    bottom: QueryBottomState,
    /// Per-statement results when a multi-statement script (`>= 2` statements) was run.
    script_outcomes: Vec<ScriptResultEntry>,
    /// Active tab inside `Results` when `script_outcomes.len() >= 2`.
    active_result_tab: ScriptResultTab,
    /// True when `bottom.result` came from a typed `EXPLAIN …` run (not exportable as tabular rows).
    result_is_explain: bool,
    /// The bound SQL of the read result in `bottom.result` (what Export → All rows runs again).
    shown_sql: Option<String>,
    /// The last Explain's plan, with its copy notice subscription.
    plan: Option<(Entity<PlanPanel>, Subscription)>,
    /// Result Charts panel over `bottom.result`, with its export status subscription.
    chart: Option<(Entity<ChartPanel>, Subscription)>,
    /// Spatial Map View panel over `bottom.result`.
    map_panel: Option<Entity<MapPanel>>,
    /// Preserved baseline history and active PlanTab across runs in this Query tab.
    plan_history: PlanHistory,
    plan_tab: PlanTab,
    /// Shared wide-grid, ColumnsPopover, and read-only CellInspector state.
    grid: ResultGridState,
    /// Document result view mode (`Table | Tree | JSON`) for `DataModel::Document` engines.
    doc_result_mode: DocumentViewMode,
    /// Collapsed node keys in Document Tree result mode.
    doc_tree_collapsed: HashSet<String>,
    toolbar_width: Rc<Cell<Pixels>>,
    /// Editor share (`EDITOR_SHARE_MIN..=EDITOR_SHARE_MAX`) of the vertical split.
    editor_share: f32,
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    library: Entity<Library>,
    history: Entity<RunHistory>,
    pending_record: Option<PendingRecord>,
    /// The History drawer, created the first time it opens and kept for the tab's life.
    drawer: Option<(Entity<HistoryDrawer>, Subscription)>,
    /// Bounds of the editor + bottom split area, captured while painting (for the splitter).
    body_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The split handle between editor and bottom pane is being dragged.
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
    vim_enabled: bool,
    vim: VimState,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DraftChanged> for QueryView {}
impl EventEmitter<LinkedSaved> for QueryView {}
impl EventEmitter<OpenQueryTab> for QueryView {}
impl EventEmitter<AskAgentSql> for QueryView {}
impl EventEmitter<FileLinked> for QueryView {}
impl EventEmitter<OpenJump> for QueryView {}
impl EventEmitter<RequestInspectorToggle> for QueryView {}
impl EventEmitter<RequestCompactDensity> for QueryView {}
impl EventEmitter<HoistedModalChanged> for QueryView {}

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
        let classifier = connection.engine.spec().classifier;
        let schema: SharedSchema = Rc::new(RefCell::new(seed.schema));
        let sampled_fields: SharedSampledFields = Rc::new(RefCell::new(HashMap::new()));
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx).default_value(seed.draft);
            if let Some(lang) = editor_language_for_classifier(classifier) {
                editor = editor.language(lang);
            }
            editor.lsp_mut().completion_provider = Some(Rc::new(SqlCompletion {
                key: key.clone(),
                classifier,
                schema: schema.clone(),
                sampled_fields: sampled_fields.clone(),
                key_tabs: seed.key_tabs,
            }));
            if classifier == ClassifierKind::RedisCli {
                editor.set_highlighter_factory(Rc::new(|_| Some(Box::new(PlainText))), cx);
                editor.lsp_mut().semantic_tokens_provider = Some(Rc::new(RedisHighlight));
            }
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
        let prefs = current_ui_prefs(cx);
        let editor_share = prefs
            .editor_share
            .clamp(EDITOR_SHARE_MIN, EDITOR_SHARE_MAX);
        let vim_enabled = prefs.vim_mode;
        let grid = ResultGridState::new(None, window, cx);
        let open_history = seed.start.is_none() && history.read(cx).open_by_default();
        let mut bottom = QueryBottomState::default();
        if open_history {
            bottom.switch_tab(QueryBottomTab::History);
        }
        let mut view = Self {
            key,
            connection_name: connection.name.clone(),
            engine: connection.engine,
            access: connection.access_mode,
            editor,
            schema,
            sampled_fields,
            running: None,
            generation: 0,
            status: None,
            status_is_error: false,
            last_error_is_query: false,
            copied_feedback: false,
            copied_seq: 0,
            error: None,
            bottom,
            script_outcomes: Vec::new(),
            active_result_tab: ScriptResultTab::Summary,
            result_is_explain: false,
            shown_sql: None,
            plan: None,
            chart: None,
            map_panel: None,
            plan_history: PlanHistory::default(),
            plan_tab: PlanTab::Diagram,
            grid,
            doc_result_mode: DocumentViewMode::Table,
            doc_tree_collapsed: HashSet::new(),
            toolbar_width: Rc::new(Cell::new(px(0.))),
            editor_share,
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            library,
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
            vim_enabled,
            vim: VimState::default(),
            _subscriptions: subscriptions,
        };
        view.sync_params(window, cx);
        if open_history {
            // Opening on History at startup leaves focus in the editor.
            view.show_drawer(false, window, cx);
        }
        view
    }

    /// Returns this view's [`CellInspector`] entity for routing into `RightDock`.
    pub fn inspector(&self) -> &Entity<CellInspector> {
        &self.grid.inspector
    }

    /// Returns whether `Shell`'s `RightDock` is currently open on `Inspector` for this view.
    pub fn is_inspector_open(&self) -> bool {
        self.grid.inspector_open
    }

    /// Updates the dock-synced open indicator for the toolbar `Inspector` button.
    pub fn set_inspector_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.grid.inspector_open != open {
            self.grid.inspector_open = open;
            cx.notify();
        }
    }

    /// Pushes a fresh [`InspectorSnapshot`] into [`CellInspector`] when `inspector_dirty` is set.
    pub fn sync_inspector_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        sync_result_inspector_if_needed(self, window, cx);
    }

    /// Re-reads the placeholders of the editor text, adding a value field for each new name.
    fn sync_params(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let names = param_names(self.engine, &self.editor.read(cx).value());
        for name in &names {
            if self.param_inputs.contains_key(name) {
                continue;
            }
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("value")));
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

    /// Whether closing the tab loses text: it differs from the `.sql` file or saved query it
    /// saves to, or the tab saves nowhere. Reads the file, so call it only on a close.
    pub fn has_unsaved_text(&self, cx: &App) -> bool {
        let text = self.editor.read(cx).value().to_string();
        let baseline = match (&self.file, &self.saved) {
            (Some(path), _) => std::fs::read_to_string(path).ok(),
            (None, Some(id)) => self
                .library
                .read(cx)
                .data()
                .saved_query(&self.key, id)
                .map(|q| q.sql.clone()),
            (None, None) => None,
        };
        query_text_unsaved(&text, baseline.as_deref())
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
        self.grid.inspector_dirty = true;
        cx.notify();
    }

    /// Whether a query is running in this tab.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Whether an export is running in this tab.
    pub fn exporting(&self) -> bool {
        self.export.running()
    }

    /// Whether the Export button is enabled: an exportable read result, no run or export under way.
    pub fn can_export(&self) -> bool {
        !self.exporting()
            && !self.result_is_explain
            && self.running.is_none()
            && self.export_sql().is_some()
    }

    /// Opens the Export dialog for the result shown.
    pub fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.export_source();
        self.export.open(source, window, cx);
    }

    /// Whether an Export dialog is currently open on this view.
    pub fn has_export_dialog(&self) -> bool {
        self.export.dialog().is_some()
    }

    /// Open Export dialog entity, hoisted by `Shell::render`.
    pub fn export_dialog(&self) -> Option<Entity<ExportDialog>> {
        self.export.dialog()
    }

    /// The bound SQL of the tabular result shown, when the policy still takes it as a read.
    fn export_sql(&self) -> Option<&str> {
        let sql = self.shown_sql.as_deref()?;
        let tabular = self
            .bottom
            .result
            .as_ref()
            .is_some_and(|result| !result.columns.is_empty());
        (tabular && exportable(self.engine, self.access, sql)).then_some(sql)
    }

    /// What the Export dialog exports: the result shown, and its SQL to run again for All rows.
    /// `None` while a typed-EXPLAIN result shows or a run is under way.
    fn export_source(&self) -> Option<ExportSource> {
        if self.result_is_explain || self.running.is_some() {
            return None;
        }
        let sql = self.export_sql()?.to_string();
        let result = self.bottom.result.as_ref()?;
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

    /// Updates sampled document field names per collection offered by MQL completion.
    #[allow(dead_code)] // Called by DocumentView / Shell wiring in Task 6.
    pub fn set_sampled_fields(&mut self, fields: HashMap<String, Vec<String>>) {
        *self.sampled_fields.borrow_mut() = fields;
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
    fn bound_text(&mut self, error_tab: QueryBottomTab, cx: &mut Context<Self>) -> Option<(String, String)> {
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
                self.error = Some((error_tab, err));
                self.bottom.switch_tab(error_tab);
                self.hide_drawer_for_result(cx);
                cx.notify();
                None
            }
        }
    }

    fn scroll_offsets(&self) -> (Pixels, Pixels) {
        (
            self.grid.list_scroll.0.borrow().base_handle.offset().y,
            self.grid.h_scroll.offset().x,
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

    fn peek_selected_cell(&mut self, cx: &mut Context<Self>) {
        let Some((r, c)) = self.grid.selected_cell else {
            return;
        };
        let Some(target) = self.cell_fk_target(r, c) else {
            return;
        };
        self.open_popover(r, c, target, cx);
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
            ..Default::default()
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
                Err(e) => Err(trf!("background task failed: {err}", err = e)),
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
                view.grid.inspector_dirty = true;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Clears the last query result before a new `RunQuery` / `RunAllQueries` and activates
    /// `Results`.
    fn start_run(&mut self, cx: &mut Context<Self>) -> u64 {
        self.hide_drawer_for_result(cx);
        self.bottom.begin_query();
        self.generation += 1;
        self.status = None;
        self.copied_feedback = false;
        self.error = None;
        self.result_is_explain = false;
        self.shown_sql = None;
        self.stash_plan_history(cx);
        self.plan = None;
        on_cleared_result(self, cx);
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

    /// Starts an Explain run on the `Explain` tab while keeping any existing `Results` dataset
    /// intact in memory.
    fn start_explain(&mut self, cx: &mut Context<Self>) -> u64 {
        self.hide_drawer_for_result(cx);
        self.bottom.begin_explain();
        self.generation += 1;
        self.status = None;
        self.copied_feedback = false;
        self.error = None;
        self.stash_plan_history(cx);
        self.plan = None;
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
                        self.error = Some((QueryBottomTab::Results, err));
                        self.bottom.switch_tab(QueryBottomTab::Results);
                        self.hide_drawer_for_result(cx);
                        cx.notify();
                        return;
                    }
                };
                let generation = self.start_run(cx);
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
                let row_limit = current_ui_prefs(cx).query_row_limit.as_usize();
                let shown_sql = sql.clone();
                let job = self.runtime.spawn(async move {
                    let driver = manager.driver(&conn).await?;
                    run_query_with_limit(&*driver, engine, access, &db, &sql, row_limit).await
                });
                self.running = Some(job.abort_handle());
                cx.spawn(async move |this, cx| {
                    let result = match job.await {
                        Ok(result) => result.map_err(|e| e.to_string()),
                        Err(e) if e.is_cancelled() => return,
                        Err(e) => Err(trf!("background task failed: {err}", err = e)),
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
                    self.error = Some((QueryBottomTab::Results, err));
                    self.bottom.switch_tab(QueryBottomTab::Results);
                    self.hide_drawer_for_result(cx);
                    cx.notify();
                    return;
                }
            }
        }
        let generation = self.start_run(cx);
        self.pending_record = Some(PendingRecord {
            sql: raw_sql,
            source: Source::Query,
            at_ms: now_ms(),
            started: Instant::now(),
        });
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let (engine, access) = (self.engine, self.access);
        let row_limit = current_ui_prefs(cx).query_row_limit.as_usize();
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            run_script_with_limit(&*driver, engine, access, &db, &bound_stmts, row_limit).await
        });
        self.running = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(result) => result.map_err(|e| e.to_string()),
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("background task failed: {err}", err = e)),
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
                self.status_is_error = false;
                self.last_error_is_query = false;
                if run.outcomes.len() >= 2 {
                    let default_tab = default_script_result_tab(&run.outcomes);
                    self.script_outcomes = run.outcomes;
                    self.select_script_result_tab(default_tab, cx);
                } else {
                    self.script_outcomes.clear();
                    self.active_result_tab = ScriptResultTab::Summary;
                    if let Some(last) = run.last_result {
                        let generation = self.generation;
                        self.load_origin_schemas(&last.columns, generation, cx);
                        self.shown_sql = run.export_sql;
                        self.sync_chart(&last, cx);
                        on_new_result(self, &last, cx);
                        self.bottom.finish_query(Some(last), false);
                    } else {
                        self.chart = None;
                        self.map_panel = None;
                        self.bottom.finish_query(None, false);
                        on_cleared_result(self, cx);
                    }
                }
            }
            Err(err) => {
                self.script_outcomes.clear();
                self.active_result_tab = ScriptResultTab::Summary;
                self.error = Some((QueryBottomTab::Results, err));
                self.last_error_is_query = true;
                self.chart = None;
                self.map_panel = None;
                self.bottom.finish_query(None, false);
                on_cleared_result(self, cx);
            }
        }
    }

    fn select_script_result_tab(&mut self, tab: ScriptResultTab, cx: &mut Context<Self>) {
        self.active_result_tab = tab;
        match tab {
            ScriptResultTab::ResultSet(idx) => {
                if let Some(entry) = self.script_outcomes.get(idx).cloned()
                    && let Some(qr) = entry.outcome.result
                {
                    let generation = self.generation;
                    self.load_origin_schemas(&qr.columns, generation, cx);
                    self.shown_sql = entry.export_sql;
                    self.sync_chart(&qr, cx);
                    on_new_result(self, &qr, cx);
                    self.bottom.finish_query(Some(qr), false);
                    return;
                }
                self.active_result_tab = ScriptResultTab::Summary;
                self.chart = None;
                self.map_panel = None;
                self.shown_sql = None;
                self.bottom.finish_query(None, false);
                on_cleared_result(self, cx);
            }
            ScriptResultTab::Summary => {
                self.chart = None;
                self.map_panel = None;
                self.shown_sql = None;
                self.bottom.finish_query(None, false);
                on_cleared_result(self, cx);
            }
        }
    }

    fn emit_ai_sql_prompt(&mut self, task: &str, cx: &mut Context<Self>) {
        let ed = self.editor.read(cx);
        let selected = ed.selected_value().to_string();
        let sql = if !selected.trim().is_empty() {
            selected
        } else {
            ed.value().to_string()
        };
        let sql_trimmed = sql.trim();
        if sql_trimmed.is_empty() {
            self.status = Some(tr("Write or select SQL first to send to AI Agent").into());
            cx.notify();
            return;
        }
        let err_block = self
            .error
            .as_ref()
            .map(|(_, e)| format!("\n\nError returned by {}:\n{}", engine_label(self.engine), e))
            .unwrap_or_default();
        let fence = code_fence_for_classifier(self.engine.spec().classifier);
        let prompt = format!(
            "{task} this {} query on database `{}` (connection `{}`):\n```{fence}\n{sql_trimmed}\n```{err_block}",
            engine_label(self.engine),
            self.key.database,
            self.connection_name,
        );
        self.status = Some(tr("Sent SQL prompt to AI Agent").into());
        self.status_is_error = false;
        cx.emit(AskAgentSql { prompt });
        cx.notify();
    }

    fn toggle_vim_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.vim_enabled = !self.vim_enabled;
        self.vim = VimState::default();
        let enabled = self.vim_enabled;
        save_ui_prefs(cx, move |p| p.vim_mode = enabled);
        self.editor.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Accepts the active SQL completion item on `Tab` (`IndentInline`) in addition to `Enter`.
    /// Must run in `capture_action` because GPUI dispatches `"tab" -> IndentInline` keybindings
    /// before `capture_key_down`. When the completion menu is closed, the action propagates so
    /// `Tab` indents normally.
    fn handle_completion_tab(
        &mut self,
        _: &IndentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor.read(cx).completion_menu_state().open {
            return;
        }
        cx.stop_propagation();
        let editor = self.editor.clone();
        window.defer(cx, move |window, cx| {
            if editor.read(cx).completion_menu_state().open {
                let focus = editor.read(cx).focus_handle(cx);
                focus.dispatch_action(
                    &Enter {
                        secondary: false,
                        shift: false,
                    },
                    window,
                    cx,
                );
            }
        });
    }

    fn handle_vim_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.vim_enabled {
            return;
        }
        let m = &ev.keystroke.modifiers;
        if m.control || m.platform || m.alt || m.function {
            return;
        }
        let (text, cursor) = {
            let ed = self.editor.read(cx);
            (ed.value().to_string(), ed.cursor())
        };
        let outcome = apply_vim_key(&mut self.vim, &text, cursor, &ev.keystroke.key, m.shift);
        if !outcome.consumed {
            return;
        }
        let final_text = if let Some(new_text) = outcome.new_text {
            self.editor.update(cx, |ed, cx| {
                ed.replace_all(new_text.clone(), window, cx);
            });
            self.sync_params(window, cx);
            cx.emit(DraftChanged(new_text.clone()));
            new_text
        } else {
            text
        };
        let (line, col) = byte_offset_to_line_utf16_col(&final_text, outcome.new_cursor);
        self.editor.update(cx, |ed, cx| {
            ed.set_cursor_position(
                gpui_kit::component::input::Position::new(line, col),
                window,
                cx,
            );
        });
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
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
    /// `engine.spec().features.supports_explain_analyze`).
    fn explain(&mut self, analyze: bool, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let features = self.engine.spec().features;
        if !features.supports_explain || (analyze && !features.supports_explain_analyze) {
            let tab = if features.supports_explain {
                QueryBottomTab::Explain
            } else {
                QueryBottomTab::Results
            };
            self.status = None;
            self.error = Some((
                tab,
                if !features.supports_explain {
                    trf!("Explain is not supported for {engine}.", engine = engine_label(self.engine))
                } else {
                    trf!("Explain Analyze is not supported for {engine}.", engine = engine_label(self.engine))
                },
            ));
            self.bottom.switch_tab(tab);
            self.hide_drawer_for_result(cx);
            cx.notify();
            return;
        }
        let Some((text, bound)) = self.bound_text(QueryBottomTab::Explain, cx) else {
            return;
        };
        // Text already written as `EXPLAIN …`: explain the statement after the prefix, with
        // ANALYZE when the prefix asked for it.
        let (sql, analyze) = match strip_explain(&bound) {
            Some((statement, asked)) => (statement.to_string(), analyze || asked),
            None => (bound, analyze),
        };
        let generation = self.start_explain(cx);
        self.pending_record = Some(PendingRecord {
            sql: text,
            source: explain_source(analyze, self.engine),
            at_ms: now_ms(),
            started: Instant::now(),
        });
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let (engine, access) = (self.engine, self.access);
        let sql_for_plan = sql.clone();
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await.map_err(|e| e.to_string())?;
            run_explain(&*driver, engine, access, &db, &sql, analyze).await
        });
        self.running = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(result) => result,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("background task failed: {err}", err = e)),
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
                    Ok(plan) => {
                        view.show_plan(plan, sql_for_plan, cx);
                        view.bottom.finish_explain(true);
                    }
                    Err(err) => {
                        view.error = Some((QueryBottomTab::Explain, err));
                        view.bottom.finish_explain(false);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Before a run or Explain replaces the plan panel, hides the History drawer, or swaps out
    /// the results grid: if keyboard focus is in one of them, move it to the editor, so focus
    /// never ends up outside the tab (where its shortcuts stop working).
    fn reclaim_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let in_panel = self
            .plan
            .as_ref()
            .is_some_and(|(panel, _)| panel.read(cx).has_focus(window, cx));
        let in_drawer = self
            .drawer
            .as_ref()
            .is_some_and(|(drawer, _)| drawer.read(cx).has_focus(window, cx));
        let in_grid = self.grid.grid_focus.is_focused(window);
        if in_panel || in_drawer || in_grid {
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    fn sync_chart(&mut self, result: &QueryResult, cx: &mut Context<Self>) {
        if let Some((panel, _)) = &self.chart {
            let cloned = result.clone();
            panel.update(cx, |p, cx| {
                p.set_result(cloned);
                cx.notify();
            });
        } else {
            let cloned = result.clone();
            let panel = cx.new(|_| ChartPanel::new(cloned));
            let sub = cx.subscribe(&panel, |this, _, msg: &ChartStatusMessage, cx| {
                this.status_is_error = msg.0;
                this.status = Some(msg.1.clone());
                cx.notify();
            });
            self.chart = Some((panel, sub));
        }
        if let Some(map) = &self.map_panel {
            map.update(cx, |m, cx| m.set_result(result, cx));
        } else {
            self.map_panel = Some(cx.new(|_| MapPanel::new(result)));
        }
    }

    /// Snapshots the active `PlanPanel`'s baseline/pin state and sub-tab before clearing it.
    fn stash_plan_history(&mut self, cx: &App) {
        if let Some((panel, _)) = &self.plan {
            let (history, tab) = panel.read(cx).export_history();
            self.plan_history = history;
            self.plan_tab = tab;
        }
    }

    /// Shows `plan` in a fresh panel while preserving baseline/pin state and the active sub-tab.
    fn show_plan(&mut self, plan: Plan, sql: String, cx: &mut Context<Self>) {
        self.stash_plan_history(cx);
        let snapshot = PlanSnapshot::new(plan, self.engine, self.key.database.clone(), sql, now_ms());
        self.plan_history.push(snapshot);
        let history = self.plan_history.clone();
        let tab = self.plan_tab;
        let panel = cx.new(|cx| PlanPanel::new(history, tab, cx));
        let copied = cx.subscribe(&panel, |this, _, _: &PlanCopied, cx| {
            this.status = Some(tr("Plan copied").into());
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
        self.script_outcomes.clear();
        self.active_result_tab = ScriptResultTab::Summary;
        match result {
            Ok(run) => {
                self.status = Some(run.summary());
                if !run.write {
                    // An `EXPLAIN …` the user wrote shows as a plan when its output reads as one.
                    let has_plan = if explained && let Ok(plan) = parse_plan(self.engine, &run.result)
                    {
                        self.show_plan(plan, sql.clone(), cx);
                        self.result_is_explain = true;
                        true
                    } else {
                        self.result_is_explain = false;
                        false
                    };
                    let generation = self.generation;
                    self.load_origin_schemas(&run.result.columns, generation, cx);
                    self.shown_sql = Some(sql);
                    self.sync_chart(&run.result, cx);
                    on_new_result(self, &run.result, cx);
                    self.bottom.finish_query(Some(run.result), has_plan);
                } else {
                    self.chart = None;
                    self.map_panel = None;
                    self.bottom.finish_query(None, false);
                    on_cleared_result(self, cx);
                }
            }
            Err(err) => {
                self.error = Some((QueryBottomTab::Results, err));
                self.last_error_is_query = true;
                self.chart = None;
                self.map_panel = None;
                self.bottom.finish_query(None, false);
                on_cleared_result(self, cx);
            }
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.running.take() {
            job.abort();
            self.generation += 1;
            // A cancelled run is in the history too (often the slow one to come back to).
            self.record(Outcome::Error("Cancelled".into()), None, cx);
            self.status = Some(tr("Cancelled").into());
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
                self.status = Some(trf!("Saved “{name}”", name = name));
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
                self.status = Some(trf!("Saved to {file}", file = name));
                if self.file.as_ref() != Some(&path) {
                    self.file = Some(path.clone());
                    cx.emit(FileLinked(path));
                }
            }
            Err(err) => {
                self.last_error_is_query = false;
                self.error = Some((
                    self.bottom.active_tab,
                    trf!("Could not save {file}: {err}", file = name, err = err),
                ))
            }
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
                    this.error = Some((
                        this.bottom.active_tab,
                        trf!("Could not open the save dialog: {err}", err = err),
                    ));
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
            prompt: Some(tr("Open SQL file").into()),
        });
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(err)) => {
                    this.update(cx, |this, cx| {
                        this.error = Some((
                            this.bottom.active_tab,
                            trf!("Could not open the file picker: {err}", err = err),
                        ));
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
                    this.error = Some((this.bottom.active_tab, err));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn start_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Name this query")));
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
                self.status = Some(trf!("Saved “{name}”", name = name));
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

    /// Hides the History drawer so Results/Explain show instead (without modifying saved pref).
    fn hide_drawer_for_result(&mut self, cx: &mut Context<Self>) {
        if let Some((drawer, _)) = &self.drawer {
            drawer.update(cx, |drawer, _| drawer.hide());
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
                        DrawerEvent::Close => this.close_history_tab(window, cx),
                        DrawerEvent::OpenTab { sql, start } => cx.emit(OpenQueryTab {
                            sql: sql.clone(),
                            start: *start,
                            file: None,
                        }),
                        DrawerEvent::Copied => {
                            this.status = Some(tr("Query copied").into());
                            cx.notify();
                        }
                    },
                );
                self.drawer = Some((drawer.clone(), events));
                drawer
            }
        };
        drawer.update(cx, |drawer, cx| drawer.show(focus, window, cx));
        cx.notify();
    }

    /// Switches the active bottom sub-tab (`Results | Explain | History`) while preserving
    /// `self.bottom.result` in memory.
    fn select_bottom_tab(
        &mut self,
        tab: QueryBottomTab,
        focus_drawer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bottom.active_tab == tab {
            return;
        }
        let in_panel = self
            .plan
            .as_ref()
            .is_some_and(|(panel, _)| panel.read(cx).has_focus(window, cx));
        let in_drawer = self
            .drawer
            .as_ref()
            .is_some_and(|(drawer, _)| drawer.read(cx).has_focus(window, cx));
        if (in_panel && tab != QueryBottomTab::Explain)
            || (in_drawer && tab != QueryBottomTab::History)
        {
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
        if tab != QueryBottomTab::History {
            self.hide_drawer_for_result(cx);
        }
        self.bottom.switch_tab(tab);
        if tab == QueryBottomTab::History {
            self.show_drawer(focus_drawer, window, cx);
        }
        cx.notify();
    }

    fn close_history_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom.active_tab == QueryBottomTab::History {
            self.bottom.toggle_history();
        }
        self.hide_drawer_for_result(cx);
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
        self.history
            .update(cx, |history, cx| history.remember_open(false, cx));
        cx.notify();
    }

    fn toggle_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.bottom.toggle_history();
        if open {
            self.show_drawer(true, window, cx);
        } else {
            self.hide_drawer_for_result(cx);
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
        self.history
            .update(cx, |history, cx| history.remember_open(open, cx));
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

    /// Drags the vertical splitter to `y`; `done` persists `editor_share` to `UiPrefs`.
    fn drag_split(&mut self, y: Pixels, done: bool, cx: &mut Context<Self>) {
        let body = self.body_bounds.get();
        let share = editor_share_at(
            y.as_f32(),
            body.origin.y.as_f32(),
            body.size.height.as_f32(),
        );
        self.editor_share = share;
        if done {
            save_ui_prefs(cx, |prefs| prefs.editor_share = share);
        }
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
                .type_role(TypeRole::Body)
                .font_weight(FontWeight::MEDIUM)
                .child(div().text_color(rgb(p.muted)).child(tr("Parameters")))
                .children(self.params.iter().filter_map(|name| {
                    let (input, _) = self.param_inputs.get(name)?;
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().font_family(mono.clone()).child(format!(":{name}")))
                            .child(
                                div()
                                    .w(ui_rem(140.))
                                    .child(Input::new(input).manta_input(InputSize::Regular)),
                            ),
                    )
                })),
        )
    }

    /// The Query pane's header controls: Run/Cancel, Columns, Inspector and `⋯`. Explain, AI,
    /// Format, Save, Export, the vim badge and the access pill sit inline while the pane is wide
    /// enough and fold into `⋯` (along with Vim Mode and Compact Rows) when it is not.
    pub fn header_controls(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let density = current_ui_prefs(cx).grid_density;
        // The menus' actions go to the editor, inside this tab's key context.
        let run_menu_target = self.editor.focus_handle(cx);
        let run_button: AnyElement = if self.running.is_some() {
            ghost_button("query-cancel", tr("Cancel"), Some(IconName::Square))
                .flex_none()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx)))
                .into_any_element()
        } else {
            MantaButton::new("query-run")
                .label(tr("Run"))
                .icon(Icon::new(IconName::Play))
                .primary()
                .size(ButtonSize::Regular)
                .tooltip(trf!("Run selection or statement at cursor ({shortcut})", shortcut = RUN_SHORTCUT))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.reclaim_focus(window, cx);
                    this.run(cx)
                }))
                .split(move |menu, _, _| {
                    menu.action_context(run_menu_target.clone())
                        .menu(
                            trf!("Run statement ({shortcut})", shortcut = RUN_SHORTCUT),
                            Box::new(RunQuery),
                        )
                        .menu(trf!("Run all ({shortcut})", shortcut = RUN_ALL_SHORTCUT), Box::new(RunAllQueries))
                })
                .into_any_element()
        };
        let menu_target = self.editor.focus_handle(cx);
        let features = self.engine.spec().features;
        let can_explain = features.supports_explain;
        let can_analyze = features.supports_explain_analyze;
        let explain = MantaButton::new("query-explain-main")
            .label(tr("Explain"))
            .icon(Icon::new(IconName::ListTree))
            .ghost()
            .size(ButtonSize::Regular)
            .tooltip(tr("Show the plan (Explain ▾ for Explain Analyze)"))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.reclaim_focus(window, cx);
                this.explain(false, cx)
            }))
            .disabled(self.running.is_some())
            // Open to the right, under the button, not over the database column.
            .split(move |menu, _, _| {
                menu.action_context(menu_target.clone())
                    .menu(tr("Explain"), Box::new(ExplainQuery))
                    .menu_with_disabled(
                        tr("Explain Analyze"),
                        Box::new(ExplainAnalyzeQuery),
                        !can_analyze,
                    )
                    .separator()
                    .label(tr("Analyze runs the query (read-only) to measure it"))
            });
        let format_btn = ghost_button("query-format", tr("Format"), Some(IconName::BroomSparkles))
            .flex_none()
            .tooltip(trf!("Format SQL ({shortcut})", shortcut = FORMAT_SHORTCUT))
            .disabled(self.running.is_some())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.format_editor(window, cx)
            }));
        let save_target = self.editor.focus_handle(cx);
        let save_tooltip = match &self.file {
            Some(path) => trf!("Save to {file} ({shortcut})", file = file_label(path), shortcut = SAVE_SHORTCUT),
            None => trf!("Save query ({shortcut})", shortcut = SAVE_SHORTCUT),
        };
        let save = MantaButton::new("query-save")
            .label(tr("Save"))
            .icon(Icon::new(IconName::Save))
            .ghost()
            .size(ButtonSize::Regular)
            .tooltip(save_tooltip)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save(window, cx)))
            .split(move |menu, _, _| {
                menu.action_context(save_target.clone())
                    .menu(tr("Save to File…"), Box::new(SaveQueryToFile))
                    .menu(tr("Open SQL File…"), Box::new(OpenSqlFile))
            });
        let readable = self.export_sql().is_some() && !self.result_is_explain;
        let can_export = self.can_export();
        let export = ghost_button("query-export", tr("Export"), Some(IconName::Download))
            .flex_none()
            .disabled(!can_export)
            .when(!readable && self.running.is_none(), |b| {
                b.tooltip(tr("Only read results can be exported"))
            })
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_export(window, cx)));
        let columns_popover = render_columns_popover_button(self, "query", 800.0, cx);
        let inspector_toggle = icon_button(
            "query-toggle-inspector",
            IconName::PanelRight,
            tr("Toggle Inspector (Space)"),
        )
        .flex_none()
        .selected(self.grid.inspector_open)
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            toggle_inspector_from_ui(this, window, cx);
        }));

        let measured = f32::from(self.toolbar_width.get());
        let toolbar_px = if measured > 0.0 { measured } else { 800.0 };
        // Leaves room for the icon, the title and the pane's close button.
        let available_right = (toolbar_px - 220.0).max(0.0);
        let vim_px = if self.vim_enabled { 112.0 } else { 0.0 };
        // Only Columns (a popover that needs its button) and `⋯` are pinned; at a narrow width
        // everything else, Run/Cancel included, folds into `⋯`.
        let right_spec = [
            (110.0, false),                                // 0: Run / Cancel
            (if can_explain { 118.0 } else { 0.0 }, false), // 1: Explain
            (74.0, false),                                 // 2: AI
            (vim_px, false),                               // 3: vim badge
            (82.0, false),                                 // 4: Format
            (98.0, false),                                 // 5: Save ▾
            (82.0, false),                                 // 6: Export
            (28.0, false),                                 // 7: Inspector
            (28.0, true),                                  // 8: Columns (pinned)
            (28.0, true),                                  // 9: More menu (pinned)
        ];
        let (inline_indices, overflow_indices) =
            partition_toolbar_actions(available_right, &right_spec, 8.0, 0.0);
        let is_inline = |idx: usize| inline_indices.contains(&idx);
        let overflow_run = overflow_indices.contains(&0);
        let overflow_explain = can_explain && overflow_indices.contains(&1);
        let overflow_ai = overflow_indices.contains(&2);
        let overflow_format = overflow_indices.contains(&4);
        let overflow_save = overflow_indices.contains(&5);
        let overflow_export = overflow_indices.contains(&6);
        let overflow_inspector = overflow_indices.contains(&7);
        let has_overflow_actions = !overflow_indices.is_empty();
        let has_error = self.error.is_some() && self.last_error_is_query;
        let is_running = self.running.is_some();
        let inspector_open = self.grid.inspector_open;
        let vim_on = self.vim_enabled;
        let weak_more = cx.entity().downgrade();
        let more_menu = icon_button("query-more-actions", IconName::Ellipsis, tr("More actions"))
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                if overflow_run {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(if is_running { tr("Cancel") } else { tr("Run") })
                            .icon(if is_running { IconName::Square } else { IconName::Play })
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| {
                                    if this.running.is_some() {
                                        this.cancel(cx)
                                    } else {
                                        this.reclaim_focus(window, cx);
                                        this.run(cx)
                                    }
                                })
                                .ok();
                            }),
                    );
                }
                if overflow_explain {
                    let w_sub = weak_more.clone();
                    menu = menu.submenu(tr("Explain"), window, cx, move |sub, _, _| {
                        let w_plain = w_sub.clone();
                        let w_analyze = w_sub.clone();
                        sub.item(MenuItem::new(tr("Explain")).on_click(move |_, window, cx| {
                            w_plain
                                .update(cx, |this, cx| {
                                    this.reclaim_focus(window, cx);
                                    this.explain(false, cx)
                                })
                                .ok();
                        }))
                        .item(
                            MenuItem::new(tr("Explain Analyze"))
                                .disabled(!can_analyze)
                                .on_click(move |_, window, cx| {
                                    w_analyze
                                        .update(cx, |this, cx| {
                                            this.reclaim_focus(window, cx);
                                            this.explain(true, cx)
                                        })
                                        .ok();
                                }),
                        )
                    });
                }
                if overflow_ai {
                    let w_ai = weak_more.clone();
                    menu = menu.submenu("AI", window, cx, move |sub, _, _| {
                        ai_prompt_items(sub, &w_ai, has_error)
                    });
                }
                if overflow_format {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Format SQL"))
                            .icon(IconName::BroomSparkles)
                            .disabled(is_running)
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| this.format_editor(window, cx))
                                    .ok();
                            }),
                    );
                }
                if overflow_save {
                    let w_save = weak_more.clone();
                    let w_save_file = weak_more.clone();
                    let w_open_file = weak_more.clone();
                    menu = menu
                        .item(
                            MenuItem::new(tr("Save"))
                                .icon(IconName::Save)
                                .on_click(move |_, window, cx| {
                                    w_save.update(cx, |this, cx| this.save(window, cx)).ok();
                                }),
                        )
                        .item(MenuItem::new(tr("Save to File…")).on_click(
                            move |_, window, cx| {
                                w_save_file
                                    .update(cx, |this, cx| this.save_to_file(window, cx))
                                    .ok();
                            },
                        ))
                        .item(MenuItem::new(tr("Open SQL File…")).on_click(
                            move |_, window, cx| {
                                w_open_file
                                    .update(cx, |this, cx| this.open_file(window, cx))
                                    .ok();
                            },
                        ));
                }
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
                if overflow_inspector {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Inspector"))
                            .icon(IconName::PanelRight)
                            .checked(inspector_open)
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| {
                                    toggle_inspector_from_ui(this, window, cx)
                                })
                                .ok();
                            }),
                    );
                }
                if has_overflow_actions {
                    menu = menu.separator();
                }
                let w_density = weak_more.clone();
                let w_vim = weak_more.clone();
                menu.item(
                    MenuItem::new(tr("Vim Mode"))
                        .checked(vim_on)
                        .on_click(move |_, window, cx| {
                            w_vim
                                .update(cx, |this, cx| this.toggle_vim_mode(window, cx))
                                .ok();
                        }),
                )
                .item(
                    MenuItem::new(tr("Compact Rows"))
                        .checked(density == GridDensity::Compact)
                        .on_click(move |_, _, cx| {
                            w_density
                                .update(cx, |_, cx| cx.emit(RequestCompactDensity))
                                .ok();
                        }),
                )
            });

        let weak_ai = cx.entity().downgrade();
        let ai_menu = ghost_button("query-ai-menu", "AI", Some(IconName::Bot))
            .flex_none()
            .dropdown_caret(true)
            .tooltip(tr("Ask AI Agent to explain, optimize, or fix SQL"))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                ai_prompt_items(menu, &weak_ai, has_error)
            });

        let vim_badge = self.vim_enabled.then(|| {
            let op_suffix = self
                .vim
                .pending_op
                .map(|op| format!(" ({op})"))
                .unwrap_or_default();
            let vim_label = format!("VIM · {}{op_suffix}", self.vim.mode.badge());
            ghost_button("query-vim-toggle", vim_label, None)
                .flex_none()
                .selected(true)
                .tooltip(tr("Vim keybindings active (click or use … menu to disable)"))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.toggle_vim_mode(window, cx);
                }))
        });

        // Not shrinkable: the header's controls box is right-aligned, so any overflow spills off
        // its left and `⋯` (last) stays visible.
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .when(is_inline(0), |d| d.child(run_button))
            .when(can_explain && is_inline(1), |d| d.child(explain))
            .when(is_inline(2), |d| d.child(ai_menu))
            .when(is_inline(3), |d| d.children(vim_badge))
            .when(is_inline(4), |d| d.child(format_btn))
            .when(is_inline(5), |d| d.child(save))
            .when(is_inline(6), |d| d.child(export))
            .child(columns_popover)
            .when(is_inline(7), |d| d.child(inspector_toggle))
            .child(more_menu)
            .into_any_element()
    }

    /// The inline name form for saving a query: a strip under the header, shown while naming.
    fn render_naming_strip(&self, p: &manta_app::ui::tokens::Palette, cx: &mut Context<Self>) -> Option<Div> {
        let (input, _) = self.naming.as_ref()?;
        Some(
            sub_strip_frame(p)
                .w_full()
                .min_w_0()
                // The field's own Escape propagates here: cancel the naming.
                .on_action(
                    cx.listener(|this, _: &Escape, window, cx| this.close_naming(window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &CloseOverlay, window, cx| this.close_naming(window, cx)),
                )
                .child(div().w(px(200.)).child(Input::new(input).manta_input(InputSize::Regular)))
                .child(primary_button("query-save-confirm", tr("Save"), None).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.confirm_name(window, cx)),
                ))
                .child(ghost_button("query-save-cancel", tr("Cancel"), None).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.close_naming(window, cx)),
                ))
                .when_some(self.name_error.clone(), |d, err| {
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.danger))
                            .child(err),
                    )
                }),
        )
    }

    /// `Grid | JSON | CSV | XML` applies to a non-EXPLAIN result shown on the Results tab
    /// (not a script's Summary).
    fn shows_text_mode_switch(&self) -> bool {
        let on_summary =
            self.script_outcomes.len() >= 2 && self.active_result_tab == ScriptResultTab::Summary;
        !on_summary
            && self.bottom.active_tab == QueryBottomTab::Results
            && self.bottom.result.as_ref().is_some_and(|r| !r.columns.is_empty())
            && !self.result_is_explain
    }

    /// The result set as the grid, or as the text/document view the switch picked.
    fn render_result_body(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.engine.spec().data_model == DataModel::Document && !self.result_is_explain {
            match self.doc_result_mode {
                DocumentViewMode::Table => return render_grid_frame(self, "query", window, cx),
                DocumentViewMode::Tree => {
                    let p = palette(cx);
                    let mono = mono_font(cx);
                    let mono_px = mono_font_size(cx);
                    let Some(res) = self.bottom.result.as_ref() else {
                        return div().into_any_element();
                    };
                    let flat = flatten_document_page(res, 24);
                    let weak = cx.entity().downgrade();
                    return render_readonly_bson_tree(
                        "query-doc-tree",
                        &flat.raw_docs,
                        &self.doc_tree_collapsed,
                        move |key, _, cx| {
                            weak.update(cx, |this, cx| {
                                if !this.doc_tree_collapsed.remove(&key) {
                                    this.doc_tree_collapsed.insert(key);
                                }
                                cx.notify();
                            })
                            .ok();
                        },
                        &p,
                        mono,
                        mono_px,
                    );
                }
                DocumentViewMode::Json => {
                    let p = palette(cx);
                    let mono = mono_font(cx);
                    let mono_px = mono_font_size(cx);
                    let Some(res) = self.bottom.result.as_ref() else {
                        return div().into_any_element();
                    };
                    let flat = flatten_document_page(res, 24);
                    let pretty = serde_json::to_string_pretty(&flat.raw_docs)
                        .unwrap_or_else(|_| "[]".into());
                    let copy_text = pretty.clone();
                    return div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(
                            div()
                                .flex_none()
                                .px_3()
                                .py_1()
                                .border_b_1()
                                .border_color(rgb(p.border))
                                .bg(rgb(p.sidebar))
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .type_role(TypeRole::Micro)
                                        .text_color(rgb(p.muted))
                                        .child(trf!("{count} documents (JSON)", count = flat.raw_docs.len())),
                                )
                                .child(
                                    ghost_button("query-doc-json-copy", tr("Copy JSON"), Some(IconName::Copy))
                                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_text.clone(),
                                            ));
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .id("query-doc-json-scroll")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .p_3()
                                .font_family(mono)
                                .text_size(px(mono_px))
                                .text_color(rgb(p.text))
                                .child(pretty),
                        )
                        .into_any_element();
                }
            }
        }
        if self.grid.text_mode != ResultTextMode::Grid && !self.result_is_explain {
            render_text_view(self, cx)
        } else {
            render_grid_frame(self, "query", window, cx)
        }
    }

    fn shows_results_footer(&self) -> bool {
        let on_summary =
            self.script_outcomes.len() >= 2 && self.active_result_tab == ScriptResultTab::Summary;
        !on_summary && shows_results_footer(self.bottom.active_tab, self.bottom.result.is_some())
    }

    fn render_bottom_sub_strip(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let active = self.bottom.active_tab;
        let show_results_footer = self.shows_results_footer();
        let row_count = self.bottom.result.as_ref().map(|r| r.rows.len());
        let ms_badge = (!show_results_footer)
            .then(|| {
                self.bottom
                    .result
                    .as_ref()
                    .map(|r| format!("{} ms", r.execution_time_ms))
            })
            .flatten();
        let status = bottom_sub_strip_status(
            self.running.is_some(),
            show_results_footer,
            self.status.as_deref(),
        );
        let (max_icon, max_tip) = if self.bottom.results_maximized {
            (IconName::Minimize2, tr("Restore editor and results split"))
        } else {
            (IconName::Maximize2, tr("Maximize results pane"))
        };
        let chart_has_data = self
            .chart
            .as_ref()
            .is_some_and(|(panel, _)| panel.read(cx).has_data())
            && !self.result_is_explain;
        let map_has_data = self
            .map_panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).has_features())
            && !self.result_is_explain;
        let status_color = if self.status_is_error {
            p.danger
        } else {
            p.muted
        };

        sub_strip_frame(&p)
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .child(
                section_tab_item(
                    "query-tab-results",
                    tr("Results"),
                    row_count,
                    false,
                    active == QueryBottomTab::Results,
                    false,
                    &p,
                )
                .when_some(ms_badge, |d, ms| {
                    d.child(
                        div()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.muted))
                            .child(ms),
                    )
                })
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.select_bottom_tab(QueryBottomTab::Results, false, window, cx);
                })),
            )
            .child(
                section_tab_item(
                    "query-tab-charts",
                    tr("Charts"),
                    None,
                    chart_has_data,
                    active == QueryBottomTab::Charts,
                    false,
                    &p,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.select_bottom_tab(QueryBottomTab::Charts, false, window, cx);
                })),
            )
            .child(
                section_tab_item(
                    "query-tab-map",
                    tr("Map"),
                    None,
                    map_has_data,
                    active == QueryBottomTab::Map,
                    false,
                    &p,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.select_bottom_tab(QueryBottomTab::Map, false, window, cx);
                })),
            )
            .when(self.engine.spec().features.supports_explain || self.plan.is_some(), |d| {
                d.child(
                    section_tab_item(
                        "query-tab-explain",
                        tr("Explain"),
                        None,
                        self.plan.is_some(),
                        active == QueryBottomTab::Explain,
                        false,
                        &p,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.select_bottom_tab(QueryBottomTab::Explain, false, window, cx);
                    })),
                )
            })
            .child(
                section_tab_item(
                    "query-tab-history",
                    tr("History"),
                    None,
                    false,
                    active == QueryBottomTab::History,
                    false,
                    &p,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.select_bottom_tab(QueryBottomTab::History, false, window, cx);
                })),
            )
            .when(self.shows_text_mode_switch(), |d| {
                let switch_el: AnyElement =
                    if self.engine.spec().data_model == DataModel::Document {
                        segmented_switch(
                            &p,
                            [
                                (DocumentViewMode::Table, tr("Table")),
                                (DocumentViewMode::Tree, tr("Tree")),
                                (DocumentViewMode::Json, "JSON"),
                            ]
                            .into_iter()
                            .map(|(mode, label)| {
                                MantaButton::new(("query-doc-mode", mode as usize))
                                    .label(label)
                                    .ghost()
                                    .selected(self.doc_result_mode == mode)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.doc_result_mode = mode;
                                        cx.notify();
                                    }))
                            }),
                        )
                        .into_any_element()
                    } else {
                        render_text_mode_switch(self, "query", cx).into_any_element()
                    };
                d.child(div().w(px(1.)).h(px(16.)).mx_1().bg(rgb(p.border)))
                    .child(switch_el)
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_end()
                    .when_some(status, |d, status| {
                        d.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(status_color))
                                .child(status),
                        )
                    }),
            )
            .child(
                icon_button("query-results-maximize", max_icon, max_tip)
                    .size(ButtonSize::IconSm)
                    .flex_none()
                    .selected(self.bottom.results_maximized)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.bottom.toggle_maximize();
                        cx.notify();
                    })),
            )
    }

    fn render_script_result_strip(
        &self,
        p: &manta_app::ui::tokens::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.active_result_tab;
        let pills = self
            .script_outcomes
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.outcome.result.is_some())
            .map(|(idx, entry)| {
                let is_active = active == ScriptResultTab::ResultSet(idx);
                let label = script_result_pill_label(entry);
                div()
                    .id(("query-script-res-tab", idx))
                    .flex_none()
                    .px_2()
                    .py(px(2.))
                    .corner_sm()
                    .cursor_pointer()
                    .text_role(TypeRole::Body)
                    .when(is_active, |d| {
                        d.bg(rgb(p.accent))
                            .text_color(rgb(p.on_accent))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!is_active, |d| {
                        d.border_1()
                            .border_color(rgb(p.border))
                            .text_color(rgb(p.text))
                            .font_weight(FontWeight::NORMAL)
                            .hover(|s| s.bg(rgb(p.hover)))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.select_script_result_tab(ScriptResultTab::ResultSet(idx), cx);
                        cx.notify();
                    }))
                    .child(label)
            });

        let summary_active = active == ScriptResultTab::Summary;
        let summary_label = trf!("Summary ({count} stmts)", count = self.script_outcomes.len());
        let summary_pill = div()
            .id("query-script-res-summary")
            .flex_none()
            .px_2()
            .py(px(2.))
            .corner_sm()
            .cursor_pointer()
            .text_role(TypeRole::Body)
            .when(summary_active, |d| {
                d.bg(rgb(p.accent))
                    .text_color(rgb(p.on_accent))
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .when(!summary_active, |d| {
                d.border_1()
                    .border_color(rgb(p.border))
                    .text_color(rgb(p.muted))
                    .font_weight(FontWeight::NORMAL)
                    .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
            })
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.select_script_result_tab(ScriptResultTab::Summary, cx);
                cx.notify();
            }))
            .child(summary_label);

        div()
            .id("query-script-res-strip")
            .flex_none()
            .w_full()
            .min_w_0()
            .h(ui_rem(28.))
            .px_2()
            .flex()
            .items_center()
            .gap_1p5()
            .overflow_x_scroll()
            .bg(rgb(p.sidebar))
            .border_b_1()
            .border_color(rgb(p.border))
            .children(pills)
            .child(summary_pill)
            .into_any_element()
    }

    fn render_script_summary(
        &self,
        p: &manta_app::ui::tokens::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = mono_font(cx);
        let mono_px = mono_font_size(cx);
        div()
            .id("query-script-summary-body")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .type_role(TypeRole::GroupLabel)
                    .text_color(rgb(p.muted))
                    .child(div().w(ui_rem(36.)).child("#"))
                    .child(div().flex_1().min_w_0().child(tr("Statement")))
                    .child(div().w(ui_rem(130.)).child(tr("Outcome")))
                    .child(div().w(ui_rem(72.)).text_right().child(tr("Duration"))),
            )
            .children(self.script_outcomes.iter().enumerate().map(|(idx, entry)| {
                let has_rows = entry.outcome.result.is_some();
                let outcome_text = if let Some(r) = &entry.outcome.result {
                    match r.rows.len() {
                        1 => tr("1 row").to_string(),
                        n => trf!("{n} rows", n = n),
                    }
                } else {
                    match entry.outcome.rows_affected {
                        1 => tr("1 row affected").to_string(),
                        n => trf!("{n} rows affected", n = n),
                    }
                };
                let row_bg = if idx % 2 == 1 { p.zebra } else { p.bg };
                div()
                    .id(("query-script-summary-row", idx))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .corner_sm()
                    .bg(rgb(row_bg))
                    .when(has_rows, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(rgb(p.hover)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.select_script_result_tab(ScriptResultTab::ResultSet(idx), cx);
                                cx.notify();
                            }))
                    })
                    .type_role(TypeRole::Body)
                    .child(
                        div()
                            .w(ui_rem(36.))
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(format!("#{}", entry.outcome.index)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(px(mono_px))
                            .text_color(rgb(p.text))
                            .child(entry.outcome.sql_preview.clone()),
                    )
                    .child(
                        div()
                            .w(ui_rem(130.))
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(if has_rows { p.accent } else { p.muted }))
                            .child(outcome_text),
                    )
                    .child(
                        div()
                            .w(ui_rem(72.))
                            .text_right()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(format!("{} ms", entry.outcome.execution_time_ms)),
                    )
            }))
            .into_any_element()
    }

    fn render_bottom_body(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        match self.bottom.active_tab {
            QueryBottomTab::Results => {
                if self.script_outcomes.len() >= 2 {
                    let inner: AnyElement = match self.active_result_tab {
                        ScriptResultTab::Summary => self.render_script_summary(&p, cx),
                        ScriptResultTab::ResultSet(_) => match &self.bottom.result {
                            Some(result) if result.columns.is_empty() => {
                                empty_state(&p, tr("No columns")).into_any_element()
                            }
                            Some(_) => self.render_result_body(window, cx),
                            None => self.render_script_summary(&p, cx),
                        },
                    };
                    // The parent is not a flex container, so fill it explicitly; the grid
                    // under the strip needs a definite height or its rows collapse to none.
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(self.render_script_result_strip(&p, cx))
                        .child(div().flex_1().min_h_0().w_full().flex().flex_col().child(inner))
                        .into_any_element()
                } else {
                    match &self.bottom.result {
                        Some(result) if result.columns.is_empty() => {
                            empty_state(&p, tr("No columns")).into_any_element()
                        }
                        Some(_) => self.render_result_body(window, cx),
                        None => div().into_any_element(),
                    }
                }
            }
            QueryBottomTab::Charts => match &self.chart {
                Some((panel, _)) if !self.result_is_explain => panel.clone().into_any_element(),
                _ => empty_state(&p, tr("Run a query to visualize results as charts")).into_any_element(),
            },
            QueryBottomTab::Map => match &self.map_panel {
                Some(panel) if !self.result_is_explain => panel.clone().into_any_element(),
                _ => empty_state(
                    &p,
                    tr("Run a query with WKT, GeoJSON, or lat/lng columns to visualize on the map"),
                )
                .into_any_element(),
            },
            QueryBottomTab::Explain => match &self.plan {
                Some((panel, _)) => panel.clone().into_any_element(),
                None if !self
                    .error
                    .as_ref()
                    .is_some_and(|(tab, _)| *tab == QueryBottomTab::Explain) =>
                {
                    empty_state(&p, tr("Run Explain to inspect the query plan")).into_any_element()
                }
                None => div().into_any_element(),
            },
            QueryBottomTab::History => self
                .drawer
                .as_ref()
                .map(|(drawer, _)| drawer.clone().into_any_element())
                .unwrap_or_else(|| div().into_any_element()),
        }
    }
}

impl ResultGridHost for QueryView {
    fn result_data(&self) -> Option<&QueryResult> {
        self.bottom.result.as_ref()
    }

    fn grid_state(&self) -> &ResultGridState {
        &self.grid
    }

    fn grid_state_mut(&mut self) -> &mut ResultGridState {
        &mut self.grid
    }

    fn engine(&self) -> EngineKind {
        self.engine
    }

    fn access(&self) -> AccessMode {
        self.access
    }

    fn database(&self) -> &str {
        &self.key.database
    }

    fn on_grid_status(&mut self, msg: String, cx: &mut Context<Self>) {
        let copied = msg == "Copied" || msg == tr("Copied");
        if copied {
            self.copied_seq = self.copied_seq.wrapping_add(1);
            let seq = self.copied_seq;
            self.copied_feedback = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COPIED_FEEDBACK_DELAY).await;
                this.update(cx, |this, cx| {
                    if this.copied_seq == seq {
                        this.copied_feedback = false;
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        if !self.shows_results_footer() {
            self.status = Some(if copied { tr("Copied").to_string() } else { msg });
        }
        cx.notify();
    }

    fn on_inspector_toggle(&mut self, req: RequestInspectorToggle, cx: &mut Context<Self>) {
        cx.emit(req);
    }

    fn cell_fk_target(&self, r: usize, c: usize) -> Option<FkTarget> {
        let result = self.bottom.result.as_ref()?;
        let (fk, indices) = origin_key(
            &result.columns,
            c,
            &self.key.database,
            &self.origin_schemas,
        )?;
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
            self.engine,
            self.access,
            &self.key.database,
            fk,
            &fk_cols,
            &fk_vals,
        )
    }

    fn row_schema(&self, result: &QueryResult) -> Option<ObjectSchema> {
        single_origin_table(&result.columns)
            .and_then(|table| self.origin_schemas.get(table).cloned())
    }

    fn open_fk_popover(&mut self, r: usize, c: usize, target: FkTarget, cx: &mut Context<Self>) {
        self.open_popover(r, c, target, cx);
    }

    fn render_cell_popover(
        &self,
        r: usize,
        c: usize,
        cell_el: AnyElement,
        cell_id: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(((pr, pc), ref pop_target)) = self.popover else {
            return cell_el;
        };
        if (pr, pc) != (r, c) {
            return cell_el;
        }
        let p = palette(cx);
        let mono = mono_font(cx);
        let state = self.peeks.get(0).unwrap_or(&PeekState::Loading);
        let weak_self = cx.entity().downgrade();
        let w_close = weak_self.clone();
        let w_open = weak_self;
        let open_target = pop_target.clone();
        Popover::new(("query-fk-peek-popover", cell_id))
            .anchor(Anchor::TopLeft)
            .open(true)
            .on_open_change(move |open, _, cx| {
                if !open {
                    w_close
                        .update(cx, |this, cx| this.close_popover(cx))
                        .ok();
                }
            })
            .trigger(fk_peek::CellAnchor(cell_el))
            .map(|pop| popover_frame(pop, cx))
            .child(fk_peek::peek_popover_card(
                &p,
                pop_target,
                state,
                mono,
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
    }

    fn open_jump(&mut self, target: FkTarget, cx: &mut Context<Self>) {
        cx.emit(OpenJump(target));
    }

    fn peek_selected(&mut self, cx: &mut Context<Self>) {
        self.peek_selected_cell(cx);
    }

    fn on_grid_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.popover.is_some() {
            self.close_popover(cx);
            self.grid.grid_focus.focus(window, cx);
            return true;
        }
        if self.grid.columns_popover_open {
            self.grid.columns_popover_open = false;
            self.grid.grid_focus.focus(window, cx);
            cx.notify();
            return true;
        }
        if self.grid.inspector_open {
            cx.emit(RequestInspectorToggle::Close);
            return true;
        }
        false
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
            self.grid.grid_focus.focus(window, cx);
        }
        if self.grid.inspector_open && self.grid.inspector_dirty {
            self.sync_inspector_if_needed(window, cx);
        }
        if !self.result_is_explain {
            sync_text_view(self, window, cx);
        }
        let p = palette(cx);
        let bounds = self.body_bounds.clone();
        let probe = canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
            .absolute()
            .size_full();
        let toast = self.export.render_toast(cx);
        let strip = self.export.render_strip(cx);
        let maximized = self.bottom.results_maximized;
        let active_error = self
            .error
            .as_ref()
            .filter(|(tab, _)| *tab == self.bottom.active_tab)
            .map(|(_, err)| err.clone());
        let editor_box = if maximized {
            div()
                .flex_none()
                .h(px(0.))
                .overflow_hidden()
                .capture_action(cx.listener(Self::handle_completion_tab))
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    this.handle_vim_key(ev, window, cx);
                }))
                .child(Editor::new(&self.editor).bordered(false).size_full())
        } else {
            div()
                .flex_none()
                .h(relative(self.editor_share))
                .min_h(px(48.))
                .capture_action(cx.listener(Self::handle_completion_tab))
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    this.handle_vim_key(ev, window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        if this.vim_enabled
                            && (this.vim.visual_anchor.is_some() || this.vim.pending_op.is_some())
                        {
                            this.vim.visual_anchor = None;
                            this.vim.pending_op = None;
                            if this.vim.mode == manta_app::vim::VimMode::Visual {
                                this.vim.mode = manta_app::vim::VimMode::Normal;
                            }
                            cx.notify();
                        }
                    }),
                )
                .child(Editor::new(&self.editor).bordered(false).size_full())
        };
        let dragging = self.dragging;
        let splitter = (!maximized).then(|| {
            div()
                .id("query-split-handle")
                .group("query-split-handle")
                .flex_none()
                .h(px(6.))
                .flex()
                .items_center()
                .cursor_row_resize()
                .child(
                    div()
                        .w_full()
                        .h(px(if dragging { 2. } else { 1. }))
                        .bg(rgb(if dragging { p.accent } else { p.border }))
                        .group_hover("query-split-handle", |s| s.h(px(2.)).bg(rgb(p.accent))),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.dragging = true;
                        window.prevent_default();
                        cx.stop_propagation();
                    }),
                )
        });
        let results_footer = self
            .bottom
            .result
            .as_ref()
            .filter(|_| self.bottom.active_tab == QueryBottomTab::Results)
            .map(|result| {
                let body_w = f32::from(self.body_bounds.get().size.width);
                let footer_w = if body_w > 0.0 {
                    body_w
                } else {
                    self.grid.effective_grid_viewport_px(window)
                };
                let copied = self.copied_feedback.then_some(tr("Copied"));
                let limit_pref = current_ui_prefs(cx).query_row_limit;
                let weak_lim = cx.entity().downgrade();
                let limit_picker = ghost_button(
                    "query-row-limit-picker",
                    trf!("Limit: {limit}", limit = limit_pref.label()),
                    None,
                )
                .flex_none()
                .dropdown_caret(true)
                .tooltip(tr("Maximum rows fetched per query"))
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut m, _, _| {
                    for preset in manta_app::ui::prefs::QueryRowLimit::ALL {
                        let w = weak_lim.clone();
                        m = m.item(
                            MenuItem::new(trf!("{n} rows", n = preset.label()))
                                .checked(preset == limit_pref)
                                .on_click(move |_, _, cx| {
                                    save_ui_prefs(cx, move |p| p.query_row_limit = preset);
                                    w.update(cx, |_, cx| cx.notify()).ok();
                                }),
                        );
                    }
                    m
                });
                render_result_status_footer(self, result, true, footer_w, copied, "query", cx)
                    .child(limit_picker)
            });
        let bottom_pane = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .when(maximized, |d| d.border_t_1().border_color(rgb(p.border)))
            .child(self.render_bottom_sub_strip(cx))
            .when_some(active_error, |d, err| {
                d.child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(err),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(self.render_bottom_body(window, cx))
                    .children(toast),
            )
            .children(results_footer);
        let main = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(probe)
            .child(editor_box)
            .children(splitter)
            .child(bottom_pane);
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
                this.toggle_history(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                if this.popover.is_some() {
                    this.close_popover(cx);
                    this.editor
                        .update(cx, |editor, cx| editor.focus(window, cx));
                } else if this.grid.columns_popover_open {
                    this.grid.columns_popover_open = false;
                    cx.notify();
                } else if this.grid.inspector_open {
                    cx.emit(RequestInspectorToggle::Close);
                } else {
                    cx.propagate();
                }
            }))
            // A press on the editor gaps or toolbar keeps typing in the editor;
            // the toolbar's buttons, fields, and the results grid take focus themselves.
            .on_mouse_down(
                MouseButton::Left,
                focus_on_press(self.editor.focus_handle(cx)),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if !this.dragging {
                    return;
                }
                if event.pressed_button == Some(MouseButton::Left) {
                    this.drag_split(event.position.y, false, cx);
                } else {
                    this.dragging = false;
                    this.drag_split(event.position.y, true, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    if std::mem::take(&mut this.dragging) {
                        this.drag_split(event.position.y, true, cx);
                    }
                }),
            )
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(data_grid::width_probe(
                self.toolbar_width.clone(),
                cx.entity().downgrade(),
            ))
            .children(self.render_naming_strip(&p, cx))
            .when(!maximized, |d| d.children(self.render_params(cx)))
            .child(div().flex_1().min_h_0().flex().child(main))
            .children(strip)
    }
}

/// The AI menu's three prompts, shared by the inline `AI ▾` button and the folded `⋯` submenu.
fn ai_prompt_items(menu: Menu, weak_ai: &WeakEntity<QueryView>, has_error: bool) -> Menu {
    let w_exp = weak_ai.clone();
    let w_opt = weak_ai.clone();
    let w_fix = weak_ai.clone();
    menu.item(
        MenuItem::new(tr("Explain SQL"))
            .icon(IconName::Bot)
            .on_click(move |_, _, cx| {
                w_exp
                    .update(cx, |this, cx| {
                        this.emit_ai_sql_prompt("Explain step-by-step", cx);
                    })
                    .ok();
            }),
    )
    .item(
        MenuItem::new(tr("Optimize SQL"))
            .icon(IconName::BroomSparkles)
            .on_click(move |_, _, cx| {
                w_opt
                    .update(cx, |this, cx| {
                        this.emit_ai_sql_prompt(
                            "Analyze indexes and optimize performance of",
                            cx,
                        );
                    })
                    .ok();
            }),
    )
    .item(
        MenuItem::new(tr("Fix Error"))
            .icon(IconName::TriangleAlert)
            .disabled(!has_error)
            .on_click(move |_, _, cx| {
                w_fix
                    .update(cx, |this, cx| {
                        this.emit_ai_sql_prompt("Diagnose and fix the error in", cx);
                    })
                    .ok();
            }),
    )
}

/// A file's name for status lines and tab titles.
pub fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ScriptResultTab {
    ResultSet(usize),
    #[default]
    Summary,
}

fn default_script_result_tab(outcomes: &[ScriptResultEntry]) -> ScriptResultTab {
    outcomes
        .iter()
        .position(|e| e.outcome.result.is_some())
        .map(ScriptResultTab::ResultSet)
        .unwrap_or(ScriptResultTab::Summary)
}

fn script_result_pill_label(entry: &ScriptResultEntry) -> String {
    let preview: String = if entry.outcome.sql_preview.chars().count() > 24 {
        let head: String = entry.outcome.sql_preview.chars().take(23).collect();
        format!("{head}…")
    } else {
        entry.outcome.sql_preview.clone()
    };
    let rows = entry
        .outcome
        .result
        .as_ref()
        .map_or(0, |r| r.rows.len());
    let rows = match rows {
        1 => tr("1 row").to_string(),
        n => trf!("{n} rows", n = n),
    };
    format!(
        "#{} {} ({rows} · {} ms)",
        entry.outcome.index, preview, entry.outcome.execution_time_ms
    )
}

fn shows_results_footer(active_tab: QueryBottomTab, has_result: bool) -> bool {
    active_tab == QueryBottomTab::Results && has_result
}

fn is_run_summary_status(status: &str) -> bool {
    // Only the separator and the numbers are the same in every language.
    status.contains(" · ") && status.bytes().any(|b| b.is_ascii_digit())
}

fn bottom_sub_strip_status(
    running: bool,
    show_results_footer: bool,
    status: Option<&str>,
) -> Option<String> {
    if running {
        Some(tr("Running…").to_string())
    } else if show_results_footer {
        status
            .filter(|s| !is_run_summary_status(s))
            .map(str::to_string)
    } else {
        status.map(str::to_string)
    }
}

/// Non-blank `text` that differs from what the tab saves to (`None`: saves nowhere).
fn query_text_unsaved(text: &str, saved: Option<&str>) -> bool {
    !text.trim().is_empty() && saved != Some(text)
}

#[cfg(test)]
mod tests {
    use manta_app::query::QueryBottomTab;
    use manta_app::ui::theme_catalog::{built_in_themes, derive_palette};
    use manta_app::ui::theme_runtime::build_highlight_theme;

    use super::{
        REDIS_TOKEN_TYPES, bottom_sub_strip_status, query_text_unsaved, redis_semantic_tokens,
        shows_results_footer,
    };

    #[test]
    fn query_text_is_unsaved_only_when_it_differs_from_its_save_target() {
        assert!(!query_text_unsaved("  \n", None));
        assert!(query_text_unsaved("SELECT 1", None));
        assert!(!query_text_unsaved("SELECT 1", Some("SELECT 1")));
        assert!(query_text_unsaved("SELECT 2", Some("SELECT 1")));
    }

    #[test]
    fn narrow_header_keeps_only_pinned_columns_and_more() {
        use manta_app::ui::chrome::partition_toolbar_actions;
        let spec = [(110.0, false), (100.0, false), (28.0, false), (28.0, true), (28.0, true)];
        let (inline, folded) = partition_toolbar_actions(0.0, &spec, 8.0, 0.0);
        assert_eq!(inline, vec![3, 4]);
        assert_eq!(folded, vec![0, 1, 2]);
    }

    #[test]
    fn results_footer_and_sub_strip_status_deduplicate_cleanly() {
        assert!(shows_results_footer(QueryBottomTab::Results, true));
        assert!(!shows_results_footer(QueryBottomTab::Results, false));
        assert!(!shows_results_footer(QueryBottomTab::Explain, true));
        assert!(!shows_results_footer(QueryBottomTab::History, true));

        assert_eq!(
            bottom_sub_strip_status(true, true, Some("5 rows · 2 ms")),
            Some("Running…".to_string())
        );
        assert_eq!(
            bottom_sub_strip_status(false, true, Some("5 rows · 2 ms")),
            None
        );
        assert_eq!(
            bottom_sub_strip_status(false, true, Some("1 row · 0 ms · truncated at 1000")),
            None
        );
        assert_eq!(
            bottom_sub_strip_status(false, true, Some("2 statements · 5 rows · 2 ms")),
            None
        );
        assert_eq!(
            bottom_sub_strip_status(false, true, Some("Saved “my query”")),
            Some("Saved “my query”".to_string())
        );
        assert_eq!(
            bottom_sub_strip_status(false, true, Some("Saved to query.sql")),
            Some("Saved to query.sql".to_string())
        );
        assert_eq!(
            bottom_sub_strip_status(false, true, Some("Cancelled")),
            Some("Cancelled".to_string())
        );
        assert_eq!(
            bottom_sub_strip_status(false, false, Some("2 rows affected · 3 ms")),
            Some("2 rows affected · 3 ms".to_string())
        );
    }

    #[test]
    fn script_result_tab_defaults_to_first_result_set_or_summary() {
        use manta_app::query::ScriptResultEntry;
        use manta_core::driver::{QueryResult, ScriptStatementOutcome};

        use super::{ScriptResultTab, default_script_result_tab, script_result_pill_label};

        let write_entry = ScriptResultEntry {
            outcome: ScriptStatementOutcome {
                index: 1,
                sql_preview: "UPDATE users SET active = 1".into(),
                rows_affected: 3,
                execution_time_ms: 2,
                result: None,
            },
            export_sql: None,
        };
        assert_eq!(
            default_script_result_tab(std::slice::from_ref(&write_entry)),
            ScriptResultTab::Summary
        );

        let read_entry = ScriptResultEntry {
            outcome: ScriptStatementOutcome {
                index: 2,
                sql_preview: "SELECT id, name FROM users ORDER BY id".into(),
                rows_affected: 0,
                execution_time_ms: 5,
                result: Some(QueryResult {
                    rows: vec![vec![], vec![]],
                    ..Default::default()
                }),
            },
            export_sql: Some("SELECT id, name FROM users ORDER BY id".into()),
        };
        assert_eq!(
            default_script_result_tab(&[write_entry, read_entry.clone()]),
            ScriptResultTab::ResultSet(1)
        );
        let label = script_result_pill_label(&read_entry);
        assert!(label.starts_with("#2 SELECT id, name FROM us"), "{label}");
        assert!(label.contains("(2 rows · 5 ms)"), "{label}");
    }

    #[test]
    fn redis_tokens_have_editor_positions() {
        let text = "\u{feff}GET a\r\n# note\r\n\n  SET \"đơn 🦀\" 5 EX 1\nPING";
        let lines: Vec<Vec<char>> = text.split('\n').map(|l| l.chars().collect()).collect();
        let (mut line, mut start) = (0, 0);
        let mut found = Vec::new();
        for token in redis_semantic_tokens(text) {
            if token.delta_line > 0 {
                (line, start) = (line + token.delta_line as usize, 0);
            }
            start += token.delta_start as usize;
            let shown = &lines[line][start..start + token.length as usize];
            let kind = REDIS_TOKEN_TYPES[token.token_type as usize];
            found.push((line, String::from_iter(shown), kind));
        }
        let expected = [
            (0, "GET", "keyword"),
            (0, "a", "function"),
            (3, "SET", "keyword"),
            (3, "\"đơn 🦀\"", "function"),
            (3, "5", "number"),
            (3, "EX", "type"),
            (3, "1", "number"),
            (4, "PING", "keyword"),
        ];
        assert_eq!(found, expected.map(|(line, text, kind)| (line, text.to_string(), kind)));
    }

    #[test]
    fn redis_token_colours_differ_from_plain_text() {
        for theme in built_in_themes() {
            let highlight = build_highlight_theme(&theme, &derive_palette(&theme));
            let colours = REDIS_TOKEN_TYPES
                .map(|name| highlight.style.syntax.style(name).and_then(|s| s.color));
            for (ix, colour) in colours.iter().enumerate() {
                assert!(colour.is_some(), "{}", theme.id);
                assert_ne!(*colour, highlight.style.editor_foreground, "{}", theme.id);
                // Rose Pine has one colour for keywords and types.
                if theme.id != "rose-pine" {
                    assert!(!colours[..ix].contains(colour), "{}: {ix}", theme.id);
                }
            }
        }
    }
}
