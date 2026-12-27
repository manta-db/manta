//! The right side of a KeyValue tab: the value of the selected key, its staged edits and how they
//! are saved. The rules are in `manta_app::keyvalue::value`; this view has the text box, the reads
//! and the writes. `keyvalue_grid` draws the rows.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{
    Input, InputEvent, InputState, Paste, Rope, Textarea, TextareaState,
};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::backup::format_bytes;
use manta_app::connection_edit::classify_change;
use manta_app::history::{NewRun, Outcome, Source};
use manta_app::keyvalue::action::{KeyAction, read_command};
use manta_app::keyvalue::json_tree::{JsonKind, JsonTree};
use manta_app::keyvalue::keys::KeyTtl;
use manta_app::keyvalue::staged::{
    KvElement, SaveBlock, TextFormat, open_format, parse_text, refusal, show_text,
};
use manta_app::keyvalue::value::{
    FilterScope, KeyValue, NewElement, Preview, RowValue, cell_text, preview,
};
use manta_app::state::now_ms;
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::chrome::{
    TypeStyleExt as _, empty_state, pane_footer_frame, segmented_switch, sub_strip_frame, ui_rem,
};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, empty_view, ghost_button, icon_button, outline_button,
    primary_button, tooltip_sized,
};
use manta_app::ui::menu::DropdownMenuExt as _;
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::MantaError;
use manta_core::connection::{AccessMode, ConnectionConfig, WorktreeKey};
use manta_core::driver::DriverProvider as _;
use manta_core::keyvalue::{
    KvApplyOutcome, KvBytes, KvKeyChange, KvKeyInfo, KvReadRequest, KvType, KvValuePage,
    MAYBE_SAVED, is_missing_key,
};
use manta_drivers::manager::ConnectionManager;
use manta_drivers::store::ConnectionStore;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

use crate::Services;
use crate::run_history::RunHistory;
use crate::views::keyvalue_dialogs::{clipboard_refusal, key_menu};
use crate::views::keyvalue_list::type_badge;
use crate::views::keyvalue_view::KeyValueView;

const FILTER_DELAY: Duration = Duration::from_millis(300);
/// Commands that the preview shows.
const PREVIEW_LINES: usize = 200;

pub enum KeyValueEditorEvent {
    OpenInQuery(String),
    /// The user pressed Refresh.
    RefreshAsked,
    /// A page arrived, with the newest type and TTL of the key.
    Loaded(KvKeyInfo),
    /// The key does not exist any more.
    Gone(KvBytes),
    /// The edits are saved, and the value is read again.
    Saved,
    /// There were no edits to save.
    NothingToSave,
    /// The edits are still there.
    NotSaved,
}

/// What the text box is for.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Target {
    /// The string or the JSON document.
    Whole,
    Row(KvElement),
    /// A part of the JSON document, by the id of its node.
    Node(u64),
    /// A new field, item, member or entry.
    New,
    /// A new part of the JSON document, inside this node.
    NewIn(u64),
}

impl Target {
    fn is_new(&self) -> bool {
        matches!(self, Self::New | Self::NewIn(_))
    }
}

/// The one way in which a tab changes a key.
#[derive(Clone)]
pub(super) struct Writer {
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    store: Arc<ConnectionStore>,
    history: Entity<RunHistory>,
    database: String,
}

impl Writer {
    /// Sends `change` once. `edited` is the connection that the user made it on. It goes on, and
    /// is recorded, also when the tab is closed.
    pub(super) fn apply(
        &self,
        edited: ConnectionConfig,
        change: KvKeyChange,
        cx: &mut App,
    ) -> oneshot::Receiver<Result<KvApplyOutcome, String>> {
        let run = NewRun {
            connection_id: edited.id.clone(),
            connection_name: edited.name.clone(),
            database: self.database.clone(),
            source: Source::Query,
            sql: change.summary_lines().join("\n"),
            at_ms: now_ms(),
            duration_ms: 0,
            outcome: Outcome::Affected(change.ops.len() as u64),
        };
        let started = Instant::now();
        let job = self.runtime.spawn(send(
            self.manager.clone(),
            self.store.clone(),
            edited,
            self.database.clone(),
            change,
        ));
        let history = self.history.clone();
        let (answer, receiver) = oneshot::channel();
        cx.spawn(async move |cx| {
            let outcome = job.await.unwrap_or_else(|e| {
                Err(format!(
                    "Background save failed: {e}. The change {MAYBE_SAVED}"
                ))
            });
            if outcome == Ok(KvApplyOutcome::Applied) {
                let run = NewRun {
                    duration_ms: started.elapsed().as_millis() as u64,
                    ..run
                };
                history.update(cx, |history, cx| history.record(run, cx));
            }
            // Nobody waits for it when the tab is closed.
            answer.send(outcome).ok();
        })
        .detach();
        receiver
    }
}

pub struct KeyValueEditor {
    /// The tab, for the actions on the key.
    view: WeakEntity<KeyValueView>,
    worktree: WorktreeKey,
    connection: ConnectionConfig,
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    pub(super) writer: Writer,
    /// Whether the server has TTLs for hash fields.
    pub(super) field_ttl: bool,

    key: Option<KvBytes>,
    pub(super) value: KeyValue,
    /// The last read found no key.
    gone: bool,
    read_abort: Option<AbortHandle>,
    /// Receives the page of `read_abort`. Dropped with it, so a late answer changes nothing.
    read_task: Option<Task<()>>,
    /// The running read replaces what is loaded.
    reloading: bool,
    /// The connection settings changed, and a read may still use the old driver.
    old_driver: bool,

    /// Names the save whose answer counts: another key gets another number.
    epoch: u64,
    /// The running read follows a save.
    saved: bool,
    /// Why the last save changed nothing, or may have.
    save_error: Option<String>,

    pub(super) target: Option<Target>,
    text: Entity<TextareaState>,
    format: TextFormat,
    /// The format that the user chose for this target.
    chosen: Option<TextFormat>,
    /// What the inputs got from the value.
    shown: Rope,
    shown_score: String,
    /// The inputs have a change that is not staged yet.
    typed: bool,
    /// The inputs are filled from the value on the next paint.
    refill: bool,
    /// What is wrong with the typed text.
    input_error: Option<String>,

    /// The name of a new hash field, stream field or JSON field.
    name: Entity<InputState>,
    score: Entity<InputState>,
    entry_id: Entity<InputState>,
    /// The fields of a new stream entry before the one in the inputs.
    entry_fields: Vec<(KvBytes, KvBytes)>,
    /// A new list item goes to the front.
    at_front: bool,
    /// The field of the open stream entry that the text box shows.
    field_ix: usize,

    /// RedisJSON as text and not as a tree.
    raw_json: bool,
    pub(super) tree: Option<Result<JsonTree, String>>,
    pub(super) closed: HashSet<u64>,
    /// The nodes of `tree` that are shown.
    pub(super) nodes: Vec<usize>,

    filter: Entity<InputState>,
    filter_task: Option<Task<()>>,
    show_groups: bool,
    preview: Option<Preview>,
    pub(super) scroll: UniformListScrollHandle,
    pub(super) grid_focus: FocusHandle,
    /// Repaints a TTL that counts down.
    tick: Option<Task<()>>,
    _input_events: Vec<Subscription>,
}

impl EventEmitter<KeyValueEditorEvent> for KeyValueEditor {}

impl Drop for KeyValueEditor {
    /// Only reads end with the tab. A save goes on, and `save` records it.
    fn drop(&mut self) {
        self.stop_read();
    }
}

impl KeyValueEditor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        worktree: WorktreeKey,
        connection: &ConnectionConfig,
        key: Option<KvBytes>,
        view: WeakEntity<KeyValueView>,
        history: Entity<RunHistory>,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let name = input("Name");
        let score = input("Score");
        let entry_id = input("ID (empty: the server chooses)");
        let filter = input("Filter");
        let text = cx.new(|cx| TextareaState::new(window, cx));
        let mut input_events: Vec<_> = [&name, &score, &entry_id]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(
                    input,
                    window,
                    |this, input, event, window, cx| match event {
                        InputEvent::Change => this.input_changed(cx),
                        InputEvent::PressEnter { .. } => this.input_entered(input, window, cx),
                        InputEvent::Blur => this.input_left(cx),
                        InputEvent::Focus => {}
                    },
                )
            })
            .collect();
        input_events.push(
            cx.subscribe(&text, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => this.input_changed(cx),
                InputEvent::Blur => this.input_left(cx),
                InputEvent::PressEnter { .. } | InputEvent::Focus => {}
            }),
        );
        input_events.push(
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.filter_task = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(FILTER_DELAY).await;
                        this.update(cx, |this, cx| this.apply_filter(cx)).ok();
                    }));
                }
                InputEvent::PressEnter { .. } => this.apply_filter(cx),
                InputEvent::Focus | InputEvent::Blur => {}
            }),
        );
        let writer = Writer {
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            store: services.store.clone(),
            history,
            database: worktree.database.clone(),
        };
        Self {
            view,
            worktree,
            connection: connection.clone(),
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            writer,
            field_ttl: false,
            value: KeyValue::new(key.clone().unwrap_or(KvBytes(Vec::new()))),
            key,
            gone: false,
            read_abort: None,
            read_task: None,
            reloading: false,
            old_driver: false,
            epoch: 0,
            saved: false,
            save_error: None,
            target: None,
            text,
            format: TextFormat::Text,
            chosen: None,
            shown: Rope::new(),
            shown_score: String::new(),
            typed: false,
            refill: false,
            input_error: None,
            name,
            score,
            entry_id,
            entry_fields: Vec::new(),
            at_front: false,
            field_ix: 0,
            raw_json: false,
            tree: None,
            closed: HashSet::new(),
            nodes: Vec::new(),
            filter,
            filter_task: None,
            show_groups: true,
            preview: None,
            scroll: UniformListScrollHandle::new(),
            grid_focus: cx.focus_handle().tab_stop(true),
            tick: None,
            _input_events: input_events,
        }
    }

    // -------------------------------------------------------------------------
    // The key and its connection
    // -------------------------------------------------------------------------

    /// Shows another key, or none. This drops the edits, so ask the user first.
    pub fn set_key(&mut self, key: Option<KvBytes>, cx: &mut Context<Self>) {
        self.stop_read();
        self.epoch += 1;
        self.value = KeyValue::new(key.clone().unwrap_or(KvBytes(Vec::new())));
        self.key = key;
        self.target = None;
        self.closed.clear();
        self.scroll = UniformListScrollHandle::new();
        self.reload(cx);
        cx.notify();
    }

    /// Reads the value from the start. This drops the edits, so ask the user first.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.key.is_none() || self.value.saving() {
            return;
        }
        self.filter_task = None;
        self.typed = false;
        self.gone = false;
        (self.save_error, self.input_error, self.preview) = (None, None, None);
        if self.is_new() {
            self.target = None;
        }
        self.reloading = true;
        let request = self.value.reload();
        self.start_read(request, cx);
    }

    /// The tab is shown: reads a value that was never read.
    pub fn load_first(&mut self, cx: &mut Context<Self>) {
        let value = &self.value;
        let untouched = value.meta().is_none() && value.error.is_none() && !value.loading();
        if self.key.is_some() && untouched && !self.gone && !value.detached() {
            self.reload(cx);
        }
    }

    pub fn set_connection(&mut self, connection: &ConnectionConfig, cx: &mut Context<Self>) {
        if classify_change(&self.connection, connection, false).details {
            self.stop_read();
            self.filter_task = None;
            self.value.connection_changed();
            self.old_driver = true;
        }
        self.connection = connection.clone();
        cx.notify();
    }

    /// The connection has a new driver. A value that could not be read, or that came from other
    /// settings, is read again, unless it has edits: those stay until the user drops them.
    pub fn reconnected(&mut self, shown: bool, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.old_driver) {
            // Also a value that was read since the change.
            self.stop_read();
            self.value.connection_changed();
        }
        let stale = self.value.detached() || self.value.error.is_some();
        let Some(key) = self.key.clone().filter(|_| stale && !self.has_edits()) else {
            return;
        };
        if shown {
            self.reload(cx);
        } else {
            self.stop_read();
            self.value = KeyValue::new(key);
            self.gone = false;
            cx.notify();
        }
    }

    fn access(&self) -> AccessMode {
        self.connection.access_mode
    }

    // -------------------------------------------------------------------------
    // Reading
    // -------------------------------------------------------------------------

    fn stop_read(&mut self) {
        if let Some(job) = self.read_abort.take() {
            job.abort();
        }
        self.read_task = None;
    }

    fn start_read(&mut self, (ticket, request): (u64, KvReadRequest), cx: &mut Context<Self>) {
        self.stop_read();
        cx.notify();
        let manager = self.manager.clone();
        let (id, database) = (
            self.worktree.connection_id.clone(),
            self.worktree.database.clone(),
        );
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&id).await?;
            driver.kv_read(&database, request).await
        });
        self.read_abort = Some(job.abort_handle());
        self.read_task = Some(cx.spawn(async move |this, cx| {
            let page = job.await.unwrap_or_else(|e| {
                Err(MantaError::Connection(format!(
                    "Background read failed: {e}"
                )))
            });
            this.update(cx, |this, cx| this.finish_read(ticket, page, cx))
                .ok();
        }));
    }

    fn finish_read(
        &mut self,
        ticket: u64,
        page: Result<KvValuePage, MantaError>,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.key.clone() else {
            return;
        };
        // The page can bring a newer value of the open row. The user typed over the older one.
        self.input_left(cx);
        let gone = page.as_ref().is_err_and(|e| is_missing_key(e, &key));
        let info = page.as_ref().ok().map(|page| KvKeyInfo {
            key: key.clone(),
            kv_type: page.kv_type.clone(),
            ttl_ms: page.ttl_ms,
        });
        let page = page.map_err(|e| e.to_string());
        let before = self.shown_value();
        if !self.value.finish(ticket, page, Instant::now()) {
            return;
        }
        self.gone = gone;
        let reloaded = std::mem::take(&mut self.reloading);
        self.value_changed(cx);
        if reloaded || (!self.typed && self.shown_value() != before) {
            self.fill_again();
        }
        if let Some(info) = info {
            cx.emit(KeyValueEditorEvent::Loaded(info));
        }
        if gone {
            cx.emit(KeyValueEditorEvent::Gone(key));
        }
        if std::mem::take(&mut self.saved) {
            cx.emit(KeyValueEditorEvent::Saved);
        }
    }

    pub(super) fn load_more(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = self.value.load_more() {
            self.start_read(request, cx);
        }
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_task = None;
        // The filter may hide the open row, but not the form for something new.
        if !self.is_new() && !self.stage_typed(cx) {
            return;
        }
        let input = self.filter.read(cx).value();
        let request = self.value.set_filter(&input);
        self.value_changed(cx);
        if let Some(request) = request {
            self.start_read(request, cx);
        }
    }

    // -------------------------------------------------------------------------
    // Editing
    // -------------------------------------------------------------------------

    /// Whether leaving now would lose something.
    pub fn has_edits(&self) -> bool {
        self.typed || self.staged_count() > 0
    }

    fn staged_count(&self) -> usize {
        self.value.staged().map_or(0, |staged| staged.len())
    }

    /// The number of edits, with the one that is typed but not staged.
    pub fn edit_count(&self) -> usize {
        let staged = self.value.staged();
        let already_counted = match &self.target {
            Some(Target::Whole | Target::Node(_) | Target::NewIn(_)) => {
                staged.is_some_and(|staged| staged.op_for(&KvElement::Whole).is_some())
            }
            Some(Target::Row(element)) => {
                staged.is_some_and(|staged| staged.op_for(element).is_some())
            }
            Some(Target::New) | None => false,
        };
        self.staged_count() + usize::from(self.typed && !already_counted)
    }

    pub fn saving(&self) -> bool {
        self.value.saving()
    }

    /// Why the edits cannot be saved, also those that are only typed.
    pub fn save_block(&self) -> Option<SaveBlock> {
        self.value
            .save_block(self.access())
            .filter(|block| !(self.typed && *block == SaveBlock::NothingStaged))
    }

    pub(super) fn edit_block(&self) -> Option<&'static str> {
        self.value.edit_block(self.access())
    }

    /// Why no key of this tab can be changed.
    pub(super) fn write_block(&self) -> Option<&'static str> {
        if self.access() == AccessMode::ReadOnly {
            Some(SaveBlock::ReadOnly.message())
        } else if self.old_driver {
            Some("The connection settings have changed. Wait for the new connection.")
        } else {
            None
        }
    }

    /// Why nothing can be done with the open key now.
    pub(super) fn action_block(&self) -> Option<&'static str> {
        self.write_block().or(if self.saving() {
            Some(SaveBlock::Saving.message())
        } else if self.gone {
            Some("This key no longer exists.")
        } else if self.value.detached() {
            Some("The connection settings have changed. Refresh the value.")
        } else {
            None
        })
    }

    /// The type and the TTL of the open key, if they are known.
    pub(super) fn shown_type(&self, now: Instant) -> Option<(KvType, KeyTtl)> {
        let meta = self.value.meta().filter(|_| !self.gone)?;
        Some((meta.kv_type.clone(), self.value.ttl_at(now)))
    }

    /// The length of the open key, if it is known.
    pub(super) fn length(&self) -> Option<String> {
        self.value.meta().map(|meta| meta.length())
    }

    fn kv_type(&self) -> Option<&KvType> {
        self.value.meta().map(|meta| &meta.kv_type)
    }

    fn has_score(&self) -> bool {
        self.kv_type() == Some(&KvType::ZSet)
    }

    /// Why the text box shows a value that cannot be changed.
    fn text_block(&self) -> Option<&'static str> {
        self.edit_block().or(match (&self.target, self.kv_type()?) {
            (Some(Target::Row(_)), KvType::Set) => {
                Some("A member cannot be changed. Delete it and add another one.")
            }
            (Some(Target::Row(_)), KvType::ZSet) => Some("Only the score can be changed."),
            (Some(Target::Row(_)), KvType::Stream) => Some("An entry cannot be changed."),
            _ => None,
        })
    }

    /// Follows a change of the pages, the edits or the filter.
    fn value_changed(&mut self, cx: &mut Context<Self>) {
        let is_json = self.kv_type() == Some(&KvType::Json);
        self.tree = (is_json && !self.raw_json)
            .then(|| self.value.whole())
            .flatten()
            .map(|whole| {
                let text = whole.as_utf8().ok_or("The document is not UTF-8 text.")?;
                JsonTree::parse(text.into())
            });
        self.show_nodes();
        let editable = self.edit_block().is_none();
        let keep = match (&self.target, self.kv_type()) {
            (_, Some(KvType::String)) => false,
            (Some(Target::Row(element)), _) => self.value.current(element).is_some(),
            (Some(Target::Node(id)), _) => self.node(*id).is_some(),
            (Some(Target::NewIn(id)), _) => self.typed || (self.node(*id).is_some() && editable),
            (Some(Target::New), _) => !is_json,
            (Some(Target::Whole) | None, _) => false,
        };
        if !keep {
            let whole = self.kv_type() == Some(&KvType::String) || (is_json && self.raw_json);
            let target = whole.then_some(Target::Whole);
            if self.target != target {
                self.target = target;
                self.typed = false;
                self.chosen = None;
                self.refill = true;
            }
        }
        if self.preview.is_some() {
            self.preview = self.make_preview();
        }
        cx.notify();
    }

    fn show_nodes(&mut self) {
        self.nodes = match &self.tree {
            Some(Ok(tree)) => tree.visible(&self.closed),
            Some(Err(_)) | None => Vec::new(),
        };
    }

    /// The position in the document of the node with this id.
    pub(super) fn node(&self, id: u64) -> Option<usize> {
        self.tree.as_ref()?.as_ref().ok()?.find(id)
    }

    /// Whether the form for something new is open.
    fn is_new(&self) -> bool {
        self.target.as_ref().is_some_and(Target::is_new)
    }

    /// The inputs show the value again. A form for something new keeps its text.
    fn fill_again(&mut self) {
        if !self.is_new() {
            self.typed = false;
            self.refill = true;
        }
    }

    fn input_changed(&mut self, cx: &mut Context<Self>) {
        let has_text = |input: &Entity<InputState>| !input.read(cx).value().is_empty();
        let text = self.text.read(cx).text();
        self.input_error = None;
        self.typed = match &self.target {
            Some(Target::New | Target::NewIn(_)) => {
                text.len() > 0
                    || !self.entry_fields.is_empty()
                    || [&self.name, &self.score, &self.entry_id]
                        .into_iter()
                        .any(has_text)
            }
            Some(Target::Row(_)) if self.has_score() => {
                self.score.read(cx).value() != self.shown_score
            }
            Some(Target::Whole | Target::Row(_) | Target::Node(_)) => *text != self.shown,
            None => false,
        };
        cx.notify();
    }

    /// The user leaves an input. Something new is added only when the user says so.
    pub(super) fn input_left(&mut self, cx: &mut Context<Self>) {
        if !self.is_new() {
            self.stage_typed(cx);
        }
    }

    /// Enter in an input above the text box. In a form it goes to the next input.
    fn input_entered(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_new() {
            self.stage_typed(cx);
        } else if *input == self.entry_id {
            self.name.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.text.update(cx, |s, cx| s.focus(window, cx));
        }
    }

    /// Makes the text box free for something else, or returns `false` and says why not. A form with
    /// text stays: the user did not say whether to add it.
    fn leave_input(&mut self, cx: &mut Context<Self>) -> bool {
        if self.typed && self.is_new() {
            self.input_error = Some("Add the new value first, or cancel it.".into());
            cx.notify();
            return false;
        }
        self.stage_typed(cx)
    }

    /// Stages what is typed. Returns `false`, and says why, if that is not possible.
    fn stage_typed(&mut self, cx: &mut Context<Self>) -> bool {
        !self.typed || self.stage_input(false, cx)
    }

    fn stage_input(&mut self, pressed_add: bool, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.target.clone() else {
            return true;
        };
        let input = self.text.read(cx).value();
        let (access, format) = (self.access(), self.format);
        let result = match &target {
            Target::Whole => self.value.edit_whole(access, format, &input),
            Target::Row(element) if self.has_score() => {
                let score = self.score.read(cx).value();
                self.value.edit_score(access, element, score.trim())
            }
            Target::Row(element) => self.value.edit_value(access, element, format, &input),
            Target::Node(id) => match (self.node(*id), &self.tree) {
                (Some(ix), Some(Ok(tree))) => {
                    self.value.edit_node(access, tree, ix, format, &input)
                }
                _ => Err("This part of the document is gone.".into()),
            },
            Target::New => self.add(&input, pressed_add, cx),
            Target::NewIn(id) => self.add_in(*id, &input, cx),
        };
        if let Err(error) = result {
            self.input_error = Some(error);
            cx.notify();
            return false;
        }
        self.typed = false;
        self.input_error = None;
        self.shown = self.text.read(cx).text().clone();
        self.shown_score = self.score.read(cx).value().to_string();
        if target.is_new() {
            self.target = None;
        }
        self.value_changed(cx);
        true
    }

    /// Stages the new element in the form.
    fn add(&mut self, text: &str, pressed_add: bool, cx: &App) -> Result<(), String> {
        let new = NewElement {
            name: &self.name.read(cx).value(),
            score: &self.score.read(cx).value(),
            id: &self.entry_id.read(cx).value(),
            fields: self.entry_fields.clone(),
            front: self.at_front,
            format: self.format,
            text,
        };
        self.value
            .add_new(self.connection.access_mode, new, pressed_add)
    }

    /// Stages the document with a new part inside the node `id`.
    fn add_in(&mut self, id: u64, input: &str, cx: &App) -> Result<(), String> {
        let new = parse_text(self.format, input)?;
        let new = new.as_utf8().ok_or("A JSON document must be UTF-8 text.")?;
        let (Some(ix), Some(Ok(tree))) = (self.node(id), &self.tree) else {
            return Err("This part of the document is gone.".into());
        };
        let is_object = tree.nodes()[ix].kind == JsonKind::Object;
        let name = self.name.read(cx).value();
        if is_object && name.is_empty() {
            return Err("A field needs a name.".into());
        }
        let document = tree.add(ix, is_object.then_some(name.as_ref()), new)?;
        self.value
            .edit_whole(self.access(), TextFormat::Json, &document)
    }

    /// Keeps the field in the form and starts another one of the same stream entry.
    fn next_entry_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value();
        let input = self.text.read(cx).value();
        let field = match parse_text(self.format, &input) {
            _ if name.is_empty() => Err("A field needs a name.".into()),
            value => value.map(|value| (text_bytes(&name), value)),
        };
        match field {
            Ok(field) => {
                self.entry_fields.push(field);
                self.name.update(cx, |s, cx| {
                    s.set_value("", window, cx);
                    s.focus(window, cx);
                });
                self.text.update(cx, |s, cx| s.set_value("", window, cx));
                self.input_changed(cx);
            }
            Err(error) => {
                self.input_error = Some(error);
                cx.notify();
            }
        }
    }

    /// Opens another part of the value. What is typed over a value is staged first. If that is not
    /// possible, or if a form has text, that stays open.
    pub(super) fn open(&mut self, target: Option<Target>, cx: &mut Context<Self>) -> bool {
        if self.target == target {
            return true;
        }
        if !self.leave_input(cx) {
            return false;
        }
        self.target = target;
        (self.field_ix, self.chosen, self.input_error) = (0, None, None);
        self.typed = false;
        self.refill = true;
        cx.notify();
        true
    }

    /// Closes the form for something new and drops its text.
    fn cancel_new(&mut self, cx: &mut Context<Self>) {
        self.typed = false;
        self.input_error = None;
        self.target = None;
        cx.notify();
    }

    fn open_new(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let has_name = match (&target, self.kv_type()) {
            (Target::NewIn(id), _) => self.node(*id).is_some_and(|ix| {
                matches!(&self.tree, Some(Ok(tree)) if tree.nodes()[ix].kind == JsonKind::Object)
            }),
            (_, Some(KvType::Hash | KvType::Stream)) => true,
            _ => false,
        };
        let is_open = self.target.as_ref() == Some(&target);
        if self.edit_block().is_none() && self.open(Some(target), cx) {
            if !is_open {
                // Before the focus: a paint in between would clear what is typed.
                self.fill(window, cx);
            }
            if has_name {
                self.name.update(cx, |s, cx| s.focus(window, cx));
            } else {
                self.text.update(cx, |s, cx| s.focus(window, cx));
            }
        }
    }

    pub(super) fn add_to_node(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new(Target::NewIn(id), window, cx);
    }

    pub(super) fn delete_row(&mut self, element: &KvElement, cx: &mut Context<Self>) {
        if self.target == Some(Target::Row(element.clone())) {
            self.typed = false;
            self.input_error = None;
        } else if !self.leave_input(cx) {
            return;
        }
        let result = self.value.delete(self.access(), element);
        self.input_error = result.err();
        self.fill_again();
        self.value_changed(cx);
    }

    pub(super) fn delete_node(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.target == Some(Target::Node(id)) {
            self.typed = false;
        } else if !self.leave_input(cx) {
            return;
        }
        self.close_node_form();
        // Staging changed the tree.
        if let (Some(ix), Some(Ok(tree))) = (self.node(id), &self.tree) {
            let document = tree.remove(ix);
            let result = self
                .value
                .edit_whole(self.access(), TextFormat::Text, &document);
            self.input_error = result.err();
            self.fill_again();
            self.value_changed(cx);
        }
    }

    /// Closes an empty form for a part of the document. Another version of the document can have
    /// another node with the same id.
    fn close_node_form(&mut self) {
        if matches!(self.target, Some(Target::NewIn(_))) {
            self.target = None;
        }
    }

    pub(super) fn toggle_node(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.closed.remove(&id) {
            self.closed.insert(id);
        }
        self.show_nodes();
        cx.notify();
    }

    /// Drops the typed text, or else the newest staged edit.
    pub fn undo(&mut self, cx: &mut Context<Self>) {
        if self.saving() {
            return;
        }
        if matches!(self.target, Some(Target::NewIn(_))) && !self.leave_input(cx) {
            return;
        }
        self.close_node_form();
        if self.typed && !self.is_new() {
            self.input_error = None;
        } else if !self.value.undo() {
            return cx.notify();
        }
        self.fill_again();
        self.value_changed(cx);
    }

    /// Drops all edits. After a conflict, or if it came from other connection settings, the value
    /// is also read again.
    pub fn discard(&mut self, cx: &mut Context<Self>) {
        if self.saving() {
            return;
        }
        if self.save_error.is_some() || self.value.detached() {
            return self.reload(cx);
        }
        self.value.discard();
        if self.is_new() {
            self.target = None;
        }
        (self.typed, self.input_error, self.preview) = (false, None, None);
        self.fill_again();
        self.value_changed(cx);
    }

    fn set_raw_json(&mut self, raw: bool, cx: &mut Context<Self>) {
        if self.raw_json != raw && self.leave_input(cx) {
            self.raw_json = raw;
            self.target = None;
            self.value_changed(cx);
        }
    }

    /// Shows the same value in another format. This stages only what was typed before.
    fn set_format(&mut self, format: TextFormat, window: &mut Window, cx: &mut Context<Self>) {
        if format == self.format {
            return;
        }
        let is_new = self.is_new();
        if !is_new && !self.stage_typed(cx) {
            return;
        }
        let input = self.text.read(cx).value();
        let bytes = match self.target_bytes() {
            _ if is_new && !input.is_empty() => parse_text(self.format, &input),
            Some(bytes) if !is_new => Ok(bytes),
            _ => {
                (self.format, self.chosen) = (format, Some(format));
                return cx.notify();
            }
        };
        match bytes.and_then(|bytes| show_text(format, &bytes)) {
            Ok(text) => {
                (self.format, self.chosen) = (format, Some(format));
                self.input_error = None;
                if is_new {
                    self.text.update(cx, |s, cx| s.set_value(text, window, cx));
                } else {
                    self.refill = true;
                }
            }
            Err(error) => self.input_error = Some(error),
        }
        cx.notify();
    }

    /// The bytes that the text box shows.
    fn target_bytes(&self) -> Option<KvBytes> {
        match self.target.as_ref()? {
            Target::Whole => self.value.whole().map(|whole| whole.into_owned()),
            Target::Row(element) => match (self.value.current(element)?, element) {
                (RowValue::Bytes(value), _) => Some(value.clone()),
                (RowValue::Fields(fields), _) => {
                    fields.get(self.field_ix).map(|(_, value)| value.clone())
                }
                (_, KvElement::Member(member)) => Some(member.clone()),
                _ => None,
            },
            Target::Node(id) => match (self.node(*id), &self.tree) {
                (Some(ix), Some(Ok(tree))) => Some(KvBytes(tree.source(ix).into())),
                _ => None,
            },
            Target::New | Target::NewIn(_) => None,
        }
    }

    /// What the inputs show of the value: the text and the score.
    fn shown_value(&self) -> (Option<KvBytes>, Option<String>) {
        let score = match &self.target {
            Some(Target::Row(element)) => match self.value.current(element) {
                Some(RowValue::Score(score)) => Some(score.into()),
                _ => None,
            },
            _ => None,
        };
        (self.target_bytes(), score)
    }

    /// Fills the inputs from the value.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.refill, self.typed) = (false, false);
        let is_new = self.is_new();
        let (bytes, score) = self.shown_value();
        let (bytes, score) = (
            bytes.unwrap_or(KvBytes(Vec::new())),
            score.unwrap_or_default(),
        );
        if is_new {
            self.entry_fields.clear();
            self.at_front = false;
            for input in [&self.name, &self.entry_id] {
                input.update(cx, |s, cx| s.set_value("", window, cx));
            }
        }
        self.score
            .update(cx, |s, cx| s.set_value(score.clone(), window, cx));
        self.shown_score = score;

        let chosen = self.chosen.filter(|f| show_text(*f, &bytes).is_ok());
        self.format = match (&self.target, chosen) {
            (_, Some(format)) => format,
            (Some(Target::Node(_) | Target::NewIn(_)), None) => TextFormat::Json,
            _ => open_format(&bytes),
        };
        let text = match is_new {
            true => String::new(),
            false => show_text(self.format, &bytes).unwrap_or_default(),
        };
        let kept = self.text.update(cx, |s, cx| {
            s.set_value(text.clone(), window, cx);
            *s.text() == text.as_str()
        });
        if !kept {
            // Leaving the text box would otherwise stage a change that nobody made.
            self.format = TextFormat::Hex;
            let hex = show_text(TextFormat::Hex, &bytes).unwrap_or_default();
            self.text.update(cx, |s, cx| s.set_value(hex, window, cx));
            self.input_error = Some("The text box would change this value, so it is Hex.".into());
        }
        self.shown = self.text.read(cx).text().clone();
    }

    // -------------------------------------------------------------------------
    // Saving
    // -------------------------------------------------------------------------

    fn make_preview(&self) -> Option<Preview> {
        let staged = self.value.staged().filter(|staged| !staged.is_empty())?;
        Some(preview(&staged.change()))
    }

    fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        if self.preview.take().is_none() && self.stage_typed(cx) {
            self.preview = self.make_preview();
        }
        cx.notify();
    }

    /// Saves the edits. Ends with one of the events for it, unless a save runs already.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving() {
            return;
        }
        if !self.stage_typed(cx) {
            return cx.emit(KeyValueEditorEvent::NotSaved);
        }
        let change = match self.value.start_save(self.access()) {
            Ok(change) => change,
            Err(SaveBlock::NothingStaged) => {
                return cx.emit(KeyValueEditorEvent::NothingToSave);
            }
            Err(block) => {
                self.save_error = Some(self.value.save_failure(block.message().into()));
                cx.notify();
                return cx.emit(KeyValueEditorEvent::NotSaved);
            }
        };
        self.save_error = None;
        cx.notify();

        let answer = self.writer.apply(self.connection.clone(), change, cx);
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let Ok(outcome) = answer.await else {
                return;
            };
            this.update(cx, |this, cx| this.finish_save(epoch, outcome, cx))
                .ok();
        })
        .detach();
    }

    fn finish_save(
        &mut self,
        epoch: u64,
        outcome: Result<KvApplyOutcome, String>,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.epoch {
            return;
        }
        cx.notify();
        let error = match outcome {
            Ok(KvApplyOutcome::Applied) => {
                self.value.end_save(true);
                self.preview = None;
                if self.old_driver {
                    // The next driver reads it: see `reconnected`.
                    self.value_changed(cx);
                    return cx.emit(KeyValueEditorEvent::Saved);
                }
                self.saved = true;
                return self.reload(cx);
            }
            Ok(KvApplyOutcome::Conflict { reason }) => {
                format!("Nothing was saved, because the key has changed: {reason}.")
            }
            Err(error) => error,
        };
        self.value.end_save(false);
        self.save_error = Some(self.value.save_failure(error));
        cx.emit(KeyValueEditorEvent::NotSaved);
    }

    // -------------------------------------------------------------------------
    // Rendering
    // -------------------------------------------------------------------------

    /// One that counts down is painted again in a second.
    pub(super) fn ttl_text(&mut self, ttl: KeyTtl, cx: &mut Context<Self>) -> String {
        if matches!(ttl, KeyTtl::Remaining(_)) && self.tick.is_none() {
            self.tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                this.update(cx, |this, cx| {
                    this.tick = None;
                    cx.notify();
                })
                .ok();
            }));
        }
        ttl.text()
    }

    fn render_header(&mut self, key: &KvBytes, p: &Palette, cx: &mut Context<Self>) -> Div {
        // The Edit button stands behind the TTL, between the two.
        let (mut facts, mut more) = (Vec::new(), Vec::new());
        if let Some(meta) = self.value.meta().filter(|_| !self.gone).cloned() {
            facts.push(meta.length());
            facts.push(match self.value.ttl_at(Instant::now()) {
                KeyTtl::Persistent => "No expiry".into(),
                KeyTtl::Expired => "Expired".into(),
                left => format!("TTL {}", self.ttl_text(left, cx)),
            });
            facts.retain(|fact| !fact.is_empty());
            more.extend(meta.encoding);
            more.extend(
                meta.memory_bytes
                    .map(|n| format!("{} in memory", format_bytes(n))),
            );
        }
        let edit_ttl = (!facts.is_empty()).then(|| {
            let (view, key, block) = (self.view.clone(), key.clone(), self.action_block());
            ghost_button("kv-ttl-edit", "Edit", None)
                .size(ButtonSize::Compact)
                .accessibility_label("Edit TTL")
                .tooltip(block.unwrap_or("Edit TTL"))
                .disabled(block.is_some())
                .on_click(move |_, window, cx| {
                    view.update(cx, |view, cx| {
                        view.start_action(KeyAction::Ttl, Some(key.clone()), window, cx);
                    })
                    .ok();
                })
        });
        let badge = self.kv_type().filter(|_| !self.gone);
        let name = cell_text(key);
        let full_name = name.clone();
        div()
            .flex_none()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .id("kv-key-name")
                            .truncate()
                            .font_family(mono_font(cx))
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(mono_font_size(cx)))
                            .text_color(rgb(p.text))
                            .tooltip(move |window, cx| {
                                tooltip_sized(Tooltip::new(full_name.clone())).build(window, cx)
                            })
                            .child(name),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_h(ui_rem(18.))
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .children(badge.map(|kv_type| type_badge(kv_type, p).flex_none()))
                            .child(div().min_w_0().truncate().child(facts.join(" · ")))
                            .children(edit_ttl)
                            .child(div().min_w_0().truncate().child(more.join(" · "))),
                    ),
            )
            .child(
                icon_button("kv-value-refresh", IconName::RefreshCw, "Refresh the value")
                    .size(ButtonSize::IconSm)
                    .disabled(self.saving())
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(KeyValueEditorEvent::RefreshAsked);
                    })),
            )
            .child(
                icon_button("kv-key-actions", IconName::Ellipsis, "Key actions")
                    .size(ButtonSize::IconSm)
                    .dropdown_menu_with_anchor(
                        Anchor::TopRight,
                        key_menu(self.view.clone(), key.clone()),
                    ),
            )
    }

    /// What went wrong, with the way out of it.
    fn render_notice(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let label = match self.has_edits() {
            true => "Discard and reload",
            false => "Reload",
        };
        let discard = || {
            outline_button("kv-discard-reload", label, None)
                .size(ButtonSize::Compact)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reload(cx)))
        };
        let (color, text, button) = if let Some(error) = &self.save_error {
            (p.danger, error.clone(), discard())
        } else if self.value.detached() && !self.saving() {
            let text = match self.has_edits() {
                true => SaveBlock::ConnectionChanged.message(),
                false => "The connection settings have changed since this value was read.",
            };
            (p.warning, text.into(), discard())
        } else {
            let error = self.value.error.as_ref().filter(|_| !self.gone)?;
            let retry = match self.has_edits() && !self.value.can_load_more() {
                true => discard(),
                false => outline_button("kv-value-retry", "Retry", None)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_more(cx))),
            };
            (p.danger, error.clone(), retry)
        };
        Some(
            div()
                .flex_none()
                .px_3()
                .py_1p5()
                .flex()
                .items_center()
                .gap_2()
                .bg(with_alpha(color, 0.12))
                .type_role(TypeRole::Secondary)
                .text_color(rgb(color))
                .child(div().flex_1().min_w_0().child(text))
                .child(button.flex_none()),
        )
    }

    /// Filter and Add of a collection.
    fn render_tools(&self, scope: Option<FilterScope>, p: &Palette, cx: &mut Context<Self>) -> Div {
        let add = match self.kv_type() {
            Some(KvType::Hash) => "Add field",
            Some(KvType::List) => "Add item",
            Some(KvType::Stream) => "Add entry",
            _ => "Add member",
        };
        sub_strip_frame(p)
            .when_some(scope, |d, scope| {
                let hint = match scope {
                    FilterScope::Server => None,
                    FilterScope::LoadedItems => Some("Searches the loaded items only"),
                };
                d.child(
                    div().flex_1().min_w(ui_rem(80.)).child(
                        Input::new(&self.filter)
                            .manta_input(InputSize::Regular)
                            .disabled(self.value.detached()),
                    ),
                )
                .children(hint.map(|hint| {
                    div()
                        .min_w_0()
                        .truncate()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(hint)
                }))
            })
            .when(scope.is_none(), |d| d.child(div().flex_1()))
            .child(
                outline_button("kv-add", add, Some(IconName::Plus))
                    .flex_none()
                    .disabled(self.edit_block().is_some())
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_new(Target::New, window, cx);
                    })),
            )
    }

    /// How much is loaded, and the way to the rest.
    fn render_loaded(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let meta = self.value.meta()?;
        let is_string = meta.kv_type == KvType::String;
        let loading = self.value.loading();
        if self.value.fully_loaded() || !(loading || self.value.can_load_more()) {
            return None;
        }
        let text = match self.value.filter() {
            "" => format!("Partly loaded, {} in all", meta.length()),
            _ => "More may match".into(),
        };
        let label = match (loading, is_string) {
            (true, _) => "Loading…",
            (false, true) => "Load all",
            (false, false) => "Load more",
        };
        Some(
            div()
                .flex_none()
                .px_3()
                .py_1()
                .border_t_1()
                .border_color(rgb(p.border))
                .flex()
                .items_center()
                .justify_between()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(div().min_w_0().truncate().child(text))
                .child(
                    ghost_button("kv-value-more", label, None)
                        .size(ButtonSize::Compact)
                        .loading(loading)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_more(cx))),
                ),
        )
    }

    fn render_groups(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let groups = self.value.groups();
        if groups.is_empty() {
            return None;
        }
        let icon = match self.show_groups {
            true => IconName::ChevronDown,
            false => IconName::ChevronRight,
        };
        let row = |cells: [String; 4]| {
            let [name, consumers, pending, last] = cells;
            let cell = |text: String| div().flex_1().min_w_0().truncate().child(text);
            div()
                .flex()
                .gap_2()
                .px_3()
                .py_0p5()
                .children([name, consumers, pending, last].map(cell))
        };
        let table = div()
            .id("kv-groups")
            .max_h(ui_rem(120.))
            .overflow_y_scroll()
            .pb_1()
            .font_family(mono_font(cx))
            .text_size(px(mono_font_size(cx)))
            .child(
                row(["Group", "Consumers", "Pending", "Last ID"].map(String::from))
                    .text_color(rgb(p.muted)),
            )
            .children(groups.iter().map(|group| {
                row([
                    cell_text(&group.name),
                    group.consumers.to_string(),
                    group.pending.to_string(),
                    group.last_id.clone(),
                ])
            }));
        Some(
            div()
                .flex_none()
                .border_t_1()
                .border_color(rgb(p.border))
                .text_color(rgb(p.text))
                .child(
                    div().flex().child(
                        ghost_button(
                            "kv-groups-toggle",
                            format!("Consumer groups ({})", groups.len()),
                            Some(icon),
                        )
                        .size(ButtonSize::Compact)
                        .aria_expanded(self.show_groups)
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.show_groups = !this.show_groups;
                                cx.notify();
                            },
                        )),
                    ),
                )
                .when(self.show_groups, |d| d.child(table)),
        )
    }

    /// The text box with its format, and the other inputs that `target` needs.
    fn render_input(&self, target: &Target, p: &Palette, cx: &mut Context<Self>) -> Div {
        let block = self.text_block();
        let is_new = target.is_new();
        let kv_type = self.kv_type();
        let title = match target {
            Target::Whole => None,
            Target::Row(KvElement::Field(name) | KvElement::Member(name)) => Some(cell_text(name)),
            Target::Row(KvElement::Index(index)) => Some(format!("Item {index}")),
            Target::Row(KvElement::EntryId(id)) => Some(format!("Entry {id}")),
            Target::Row(KvElement::Whole) => None,
            Target::Node(id) => match (self.node(*id), &self.tree) {
                (Some(ix), Some(Ok(tree))) if ix > 0 => Some(tree.nodes()[ix].label.clone()),
                _ => Some("Document".into()),
            },
            Target::New => Some(
                match kv_type {
                    Some(KvType::Hash) => "New field",
                    Some(KvType::List) => "New item",
                    Some(KvType::Stream) => "New entry",
                    _ => "New member",
                }
                .into(),
            ),
            Target::NewIn(_) => Some("New value".into()),
        };
        let formats = [
            (TextFormat::Text, "Text"),
            (TextFormat::Json, "JSON"),
            (TextFormat::Hex, "Hex"),
        ]
        .map(|(format, label)| {
            MantaButton::new(label)
                .label(label)
                .ghost()
                .selected(self.format == format)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_format(format, window, cx);
                }))
        });
        let line = || {
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap_2()
                .type_role(TypeRole::Secondary)
        };
        let top = line()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(p.text))
                    .children(title),
            )
            .child(segmented_switch(p, formats))
            .when(matches!(target, Target::Row(_) | Target::Node(_)), |d| {
                d.child(
                    icon_button("kv-pane-close", IconName::X, "Close")
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.open(None, cx);
                        })),
                )
            });
        let input = |state: &Entity<InputState>| {
            div().flex_1().min_w(ui_rem(100.)).child(
                Input::new(state)
                    .manta_input(InputSize::Regular)
                    .disabled(self.edit_block().is_some()),
            )
        };
        let name = || {
            input(&self.name).capture_action(cx.listener(|this, _: &Paste, _, cx| {
                if let Some(why) = clipboard_refusal(cx) {
                    cx.stop_propagation();
                    this.input_error = Some(why.into());
                    cx.notify();
                }
            }))
        };
        let is_score_row = matches!(target, Target::Row(_)) && self.has_score();
        let fields = match (target, kv_type) {
            (Target::New, Some(KvType::Hash)) => Some(line().child(name())),
            (Target::New, Some(KvType::ZSet)) => Some(line().child(input(&self.score))),
            (Target::New, Some(KvType::List)) => Some(line().child(segmented_switch(
                p,
                [(false, "At the end"), (true, "At the front")].map(|(front, label)| {
                    MantaButton::new(label)
                        .label(label)
                        .ghost()
                        .selected(self.at_front == front)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.at_front = front;
                            cx.notify();
                        }))
                }),
            ))),
            (Target::New, Some(KvType::Stream)) => Some(
                line()
                    .child(input(&self.entry_id))
                    .child(name())
                    .child(
                        outline_button("kv-entry-field", "Next field", None).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.next_entry_field(window, cx);
                            }),
                        ),
                    ),
            ),
            (Target::NewIn(id), _) => self
                .node(*id)
                .filter(|ix| {
                    matches!(&self.tree, Some(Ok(tree)) if tree.nodes()[*ix].kind == JsonKind::Object)
                })
                .map(|_| line().child(name())),
            (Target::Row(element), Some(KvType::Stream)) => {
                let fields = match self.value.current(element) {
                    Some(RowValue::Fields(fields)) => fields,
                    _ => &[],
                };
                Some(line().children(fields.iter().enumerate().map(|(ix, (name, _))| {
                    MantaButton::new(("kv-entry-field", ix))
                        .label(cell_text(name))
                        .ghost()
                        .size(ButtonSize::Compact)
                        .selected(self.field_ix == ix)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.field_ix = ix;
                            this.refill = true;
                            cx.notify();
                        }))
                })))
            }
            _ if is_score_row => Some(line().child("Score").child(input(&self.score))),
            _ => None,
        };
        let added = (target == &Target::New && !self.entry_fields.is_empty()).then(|| {
            let fields = self.entry_fields.iter().enumerate();
            line().children(fields.map(|(ix, (name, value))| {
                ghost_button(
                    ("kv-entry-added", ix),
                    format!("{}: {}", cell_text(name), cell_text(value)),
                    Some(IconName::X),
                )
                .size(ButtonSize::Compact)
                .max_w_full()
                .tooltip("Remove this field")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.entry_fields.remove(ix);
                    this.input_changed(cx);
                }))
            }))
        });
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_1p5()
            .px_3()
            .py_2()
            .child(top)
            .children(fields)
            .children(added)
            .child(
                div()
                    .flex_1()
                    .min_h(ui_rem(40.))
                    .font_family(mono_font(cx))
                    .child(
                        Textarea::new(&self.text)
                            .small()
                            .text_size(px(mono_font_size(cx)))
                            .h(relative(1.))
                            .readonly(block.is_some())
                            .aria_label("Value"),
                    ),
            )
            .children(
                self.input_error
                    .clone()
                    .map(|error| line().text_color(rgb(p.danger)).child(error)),
            )
            .children(
                block
                    .filter(|_| !self.saving() && self.access() != AccessMode::ReadOnly)
                    .map(|why| line().text_color(rgb(p.muted)).child(why)),
            )
            .when(is_new, |d| {
                d.child(
                    line()
                        .justify_end()
                        .child(
                            ghost_button("kv-new-cancel", "Cancel", None).on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.grid_focus.focus(window, cx);
                                    this.cancel_new(cx);
                                },
                            )),
                        )
                        .child(
                            outline_button("kv-new-add", "Add", None)
                                .disabled(self.edit_block().is_some())
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    if this.stage_input(true, cx) {
                                        // This button is gone now, and Ctrl+S needs a focus.
                                        this.grid_focus.focus(window, cx);
                                    }
                                })),
                        ),
                )
            })
    }

    fn render_body(
        &mut self,
        kv_type: &KvType,
        p: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = self.target.clone();
        let column = || div().flex_1().min_h_0().flex().flex_col();
        let rows = match kv_type {
            KvType::Other(name) => {
                return empty_view(
                    IconName::Key,
                    format!("Manta cannot show values of the type {name}"),
                    cx,
                )
                .child(
                    outline_button("kv-open-query", "Open in Query", None).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            if let Some(key) = &this.key {
                                let command = read_command(key, &KvType::Other(String::new()));
                                cx.emit(KeyValueEditorEvent::OpenInQuery(command));
                            }
                        },
                    )),
                )
                .into_any_element();
            }
            KvType::String => {
                return column()
                    .children(target.map(|target| self.render_input(&target, p, cx)))
                    .children(self.render_loaded(p, cx))
                    .into_any_element();
            }
            KvType::Json => {
                let modes = [(false, "Tree"), (true, "Raw")].map(|(raw, label)| {
                    MantaButton::new(label)
                        .label(label)
                        .ghost()
                        .selected(self.raw_json == raw)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_raw_json(raw, cx);
                        }))
                });
                let body = column().child(sub_strip_frame(p).child(segmented_switch(p, modes)));
                match &self.tree {
                    None => body,
                    Some(Err(error)) => body.child(empty_state(p, error.clone())),
                    Some(Ok(_)) => body.child(self.render_tree(p, window, cx)),
                }
            }
            KvType::Hash | KvType::List | KvType::Set | KvType::ZSet | KvType::Stream => {
                let scope = self.value.filter_scope();
                let grid = if self.value.row_count() > 0 {
                    self.render_grid(kv_type, p, window, cx)
                } else if self.value.loading() {
                    column().track_focus(&self.grid_focus)
                } else {
                    let text = match self.value.filter() {
                        "" => "No entries",
                        _ if self.value.fully_loaded() => "Nothing matches",
                        _ => "Nothing matches so far",
                    };
                    // Ctrl+S needs a focus also without rows.
                    column()
                        .track_focus(&self.grid_focus)
                        .child(empty_state(p, text))
                };
                column()
                    .child(self.render_tools(scope, p, cx))
                    .child(grid)
                    .children(self.render_loaded(p, cx))
                    .children(self.render_groups(p, cx))
            }
        };
        // A mistake with a row that is not open.
        let error = self.input_error.clone().filter(|_| target.is_none());
        rows.when_some(target, |d, target| {
            let pane = self.render_input(&target, p, cx);
            let pane = match target {
                Target::Whole => div().flex_1().min_h_0(),
                _ => div()
                    .flex_none()
                    .h(relative(0.45))
                    .border_t_1()
                    .border_color(rgb(p.border)),
            }
            .child(pane);
            d.child(pane)
        })
        .children(error.map(|error| {
            div()
                .flex_none()
                .px_3()
                .py_1p5()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.danger))
                .child(error)
        }))
        .into_any_element()
    }

    fn render_preview(&self, preview: &Preview, p: &Palette, cx: &App) -> Stateful<Div> {
        let hidden = preview.lines.len().saturating_sub(PREVIEW_LINES);
        let lines = preview.lines.iter().take(PREVIEW_LINES).cloned();
        div()
            .id("kv-preview")
            .flex_none()
            .max_h(ui_rem(160.))
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.bg))
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .font_family(mono_font(cx))
                    .text_size(px(mono_font_size(cx)))
                    .text_color(rgb(p.text))
                    .children(lines.map(|line| div().child(line))),
            )
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .children((hidden > 0).then(|| format!("{hidden} more commands. ")))
                    .child(preview.note.clone()),
            )
    }

    fn render_footer(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let (count, saving) = (self.edit_count(), self.saving());
        let block = self.save_block();
        let (color, status) = match block {
            _ if saving => (p.muted, "Saving…".into()),
            Some(SaveBlock::ReadOnly | SaveBlock::TooLarge | SaveBlock::PartlyLoaded)
                if count > 0 =>
            {
                (p.warning, block.map_or("", SaveBlock::message).to_string())
            }
            _ if self.access() == AccessMode::ReadOnly => {
                (p.muted, SaveBlock::ReadOnly.message().into())
            }
            _ if count == 1 => (p.staged_text, "1 change".into()),
            _ if count > 1 => (p.staged_text, format!("{count} changes")),
            _ => (p.muted, "No changes".into()),
        };
        pane_footer_frame(p)
            .border_t_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(color))
                    .child(status),
            )
            .when(count > 0, |d| {
                d.child(
                    ghost_button("kv-preview", "Preview", None)
                        .size(ButtonSize::Compact)
                        .selected(self.preview.is_some())
                        .disabled(saving)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.toggle_preview(cx);
                        })),
                )
                .child(
                    ghost_button("kv-discard", "Discard", None)
                        .size(ButtonSize::Compact)
                        .disabled(saving)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.discard(cx))),
                )
                .child(
                    primary_button("kv-save", "Save", None)
                        .size(ButtonSize::Compact)
                        .disabled(block.is_some())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
                )
            })
    }
}

impl Render for KeyValueEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let Some(key) = self.key.clone() else {
            return empty_view(IconName::Key, "Select a key", cx);
        };
        if self.refill {
            self.fill(window, cx);
        }
        if self.filter_task.is_none() && self.filter.read(cx).value() != self.value.filter() {
            // Another key, or a type that filters differently.
            let filter = self.value.filter().to_string();
            self.filter
                .update(cx, |s, cx| s.set_value(filter, window, cx));
        }
        let kv_type = self.kv_type().cloned();
        let body = match kv_type {
            _ if self.gone && !self.has_edits() => {
                empty_view(IconName::Key, "This key no longer exists", cx).into_any_element()
            }
            Some(kv_type) => self.render_body(&kv_type, &p, window, cx),
            None if self.value.loading() => empty_state(&p, "Loading…").into_any_element(),
            None => div().flex_1().into_any_element(),
        };
        let editable = !self.gone && !matches!(self.kv_type(), Some(KvType::Other(_)) | None);
        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(self.render_header(&key, &p, cx))
            .children(self.render_notice(&p, cx))
            .child(body)
            .children(
                self.preview
                    .as_ref()
                    .map(|preview| self.render_preview(preview, &p, cx)),
            )
            .when(editable || self.has_edits(), |d| {
                d.child(self.render_footer(&p, cx))
            })
    }
}

fn text_bytes(text: &str) -> KvBytes {
    KvBytes(text.into())
}

/// Sends a save. `edited` is the connection that the edits were made on: connecting can take so
/// long that its settings change meanwhile.
async fn send(
    manager: Arc<ConnectionManager>,
    store: Arc<ConnectionStore>,
    edited: ConnectionConfig,
    database: String,
    change: KvKeyChange,
) -> Result<KvApplyOutcome, String> {
    let driver = manager
        .driver(&edited.id)
        .await
        .map_err(|e| e.to_string())?;
    let now = store.get(&edited.id).map_err(|e| e.to_string())?;
    if let Some(why) = refusal(&edited, now.as_ref()) {
        return Err(why.into());
    }
    driver
        .kv_apply(&database, change)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::Rope;

    /// Only the `Rope` in which the text box keeps its text. `fill` compares the text of the box
    /// itself with the value, and shows Hex if they differ.
    #[test]
    fn a_rope_keeps_every_line_end() {
        for text in [
            "a\r\nb\rc\td\n\n \t\r\n\n",
            "\r",
            "\n",
            "",
            "\u{2028}\u{85}\u{b}",
        ] {
            let rope = Rope::from(text);
            assert_eq!(rope, text);
            assert_eq!(rope.to_string(), text);
        }
        assert_ne!(Rope::from("a\nb"), "a\r\nb");
    }
}
