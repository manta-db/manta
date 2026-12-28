//! Key browser of a key-value connection (`DataModel::KeyValue`), one per `TabKind::KeyValue`
//! tab: a search over the key names, the loaded keys (`keyvalue_list`) and the value of the
//! selected key (`keyvalue_editor`).

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_edit::classify_change;
use manta_app::export::dialog::ExportOrigin;
use manta_app::keyvalue::action::KeyAction;
use manta_app::keyvalue::dialogs::{Dialogs, Leave};
use manta_app::keyvalue::keys::{KeyRow, KeyTtl, RowId};
use manta_app::keyvalue::scan::{KeyScan, Loaded, Press};
use manta_app::keyvalue::value::cell_text;
use manta_app::keyvalue::{PatternDelete, search_pattern, search_text, type_filters};
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::chrome::{
    ModalKind, TypeStyleExt as _, modal_shell, modal_spec, segmented_switch, ui_rem,
};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, danger_button, ghost_button, icon_button, outline_button,
    primary_button,
};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use manta_app::ui::shortcuts::{CommitStaged, KEY_VALUE, UndoStaged};
use manta_app::ui::theme_runtime::{mono_font, palette, ui_scale_factor};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::driver::DriverProvider as _;
use manta_core::keyvalue::{KvBytes, KvScanPage, KvType};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::Services;
use crate::run_history::RunHistory;
use crate::views::HoistedModalChanged;
use crate::views::export_controller::{ExportController, ExportSource};
use crate::views::keyvalue_dialogs::TabDialog;
use crate::views::keyvalue_editor::{KeyValueEditor, KeyValueEditorEvent};

const SEARCH_DELAY: Duration = Duration::from_millis(300);
/// Widths at 100% UI scale.
const LIST_WIDTH: f32 = 420.0;
const LIST_MIN_WIDTH: f32 = 220.0;
const DETAIL_MIN_WIDTH: f32 = 160.0;

/// Events emitted by [`KeyValueView`] to [`crate::panes::Shell`].
pub enum KeyValueViewEvent {
    OpenInQuery(String),
    /// The user selected another key. Not sent while the view starts or loads.
    SelectionChanged(Option<String>),
    KeyspaceChanged,
    /// This tab changed these keys, so other tabs can show old values. `list`: also a name or a
    /// TTL, not only a value.
    KeysChanged { keys: Vec<KvBytes>, list: bool },
    /// A delete by pattern on this connection ended, so other tabs can show deleted keys.
    KeysDeleted(Box<ConnectionConfig>, PatternDelete),
}

/// The key browsers that are open, for the completion of key names. A closed one is gone from its
/// handle.
pub type KeyTabs = Rc<RefCell<Vec<(WorktreeKey, WeakEntity<KeyValueView>)>>>;

pub struct KeyValueView {
    pub(super) key: WorktreeKey,
    pub(super) connection: ConnectionConfig,
    pub(super) runtime: Handle,
    pub(super) manager: Arc<ConnectionManager>,

    search: Entity<InputState>,
    /// Waits for the end of the typing.
    search_task: Option<Task<()>>,
    /// What [`Self::search_for`] asked for. The box takes it at the next `render`.
    asked: Option<String>,
    pub(super) has_json: bool,
    /// Whether to ask what the server can do when the tab is shown.
    ask_capabilities: bool,
    shown: bool,

    pub(super) scan: KeyScan,
    scan_abort: Option<AbortHandle>,
    /// Receives the page of `scan_abort`. Dropped with it, so a stopped scan adds nothing.
    scan_task: Option<Task<()>>,

    pub(super) tree: bool,
    /// `scan.list.rows(tree)`, taken again only when the list changes.
    pub(super) rows: Arc<Vec<KeyRow>>,
    pub(super) row_height: Pixels,
    pub(super) scroll: UniformListScrollHandle,
    pub(super) list_focus: FocusHandle,
    /// The row that the arrow keys start from, and its place in `rows`.
    pub(super) cursor: Option<RowId>,
    pub(super) cursor_ix: Option<usize>,
    /// The key on the right side.
    pub(super) selected: Option<KvBytes>,
    pub(super) editor: Entity<KeyValueEditor>,
    /// The dialog of an action, and what waits until the edits of the selected key are left.
    pub(super) dialogs: Dialogs<TabDialog>,
    /// Whether to save the edits is asked before what waits.
    asking: bool,
    dialog_focus: FocusHandle,
    export: ExportController<Self>,
    /// What the last export was asked for, so that Retry exports the same keys.
    export_pattern: String,
    pub(super) split: Entity<ResizableState>,
    /// Repaints a TTL that counts down.
    tick: Option<Task<()>>,
    _search_events: Subscription,
    _editor_events: Subscription,
}

impl EventEmitter<KeyValueViewEvent> for KeyValueView {}
impl EventEmitter<HoistedModalChanged> for KeyValueView {}

impl Drop for KeyValueView {
    fn drop(&mut self) {
        self.stop_job();
    }
}

impl KeyValueView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        key: WorktreeKey,
        conn: &ConnectionConfig,
        pattern: String,
        selected: Option<String>,
        history: Entity<RunHistory>,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Type text or a pattern, e.g. user:*"))
                .default_value(search_text(&pattern))
        });
        let search_events = cx.subscribe(&search, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.search_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SEARCH_DELAY).await;
                    this.update(cx, |this, cx| this.start_scan(cx)).ok();
                }));
            }
            InputEvent::PressEnter { .. } => this.start_scan(cx),
            InputEvent::Focus | InputEvent::Blur => {}
        });
        let selected = selected.and_then(|name| KvBytes::parse_display(&name).ok());
        let weak = cx.weak_entity();
        let editor = cx.new(|cx| {
            KeyValueEditor::new(
                key.clone(),
                conn,
                selected.clone(),
                weak,
                history,
                services,
                window,
                cx,
            )
        });
        let editor_events = cx.subscribe_in(&editor, window, Self::on_editor_event);
        let mut view = Self {
            key,
            connection: conn.clone(),
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            search,
            search_task: None,
            asked: None,
            has_json: true,
            ask_capabilities: true,
            shown: false,
            scan: KeyScan::new(conn.key_separator().into()),
            scan_abort: None,
            scan_task: None,
            tree: true,
            rows: Arc::default(),
            row_height: px(0.),
            scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            cursor: selected.clone().map(RowId::Key),
            cursor_ix: None,
            selected,
            editor,
            dialogs: Dialogs::default(),
            asking: false,
            dialog_focus: cx.focus_handle(),
            export: ExportController::new(|v| &mut v.export, Self::export_source),
            export_pattern: String::new(),
            split: cx.new(|_| ResizableState::default()),
            tick: None,
            _search_events: search_events,
            _editor_events: editor_events,
        };
        // It waits until `set_shown`.
        view.start_scan(cx);
        view
    }

    /// The user asked for the tab by the name `pattern`. It can show another search by now. The
    /// open key and its edits stay.
    pub fn search_for(&mut self, pattern: String, cx: &mut Context<Self>) {
        self.asked = Some(pattern);
        cx.notify();
    }

    fn show_asked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.asked.take().map(|pattern| search_text(&pattern)) else {
            return;
        };
        if self.search.read(cx).value() != text || self.scan.type_filter.is_some() {
            self.search.update(cx, |search, cx| search.set_value(text, window, cx));
            self.search(None, cx);
        }
    }

    /// Whether a pane shows the tab. A hidden tab reads nothing new.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.shown = shown;
        let was_running = self.scan.running();
        self.scan.show(shown, Instant::now());
        if self.scan.running() != was_running {
            self.run(cx);
        }
        if shown {
            if std::mem::take(&mut self.ask_capabilities) {
                self.load_capabilities(cx);
            }
            self.editor.update(cx, |editor, cx| editor.load_first(cx));
        }
    }

    pub fn set_connection(&mut self, conn: &ConnectionConfig, cx: &mut Context<Self>) {
        // Another server: its keys must not mix with the loaded ones.
        if classify_change(&self.connection, conn, false).details {
            self.search_task = None;
            self.stop_job();
            self.scan.clear();
            self.stop_leaving(cx);
        }
        self.scan.list.set_separator(conn.key_separator());
        self.update_rows();
        self.editor
            .update(cx, |editor, cx| editor.set_connection(conn, cx));
        self.connection = conn.clone();
        cx.notify();
    }

    /// The connection has a new driver. A list without keys, because the settings changed or the
    /// server was away, loads now, or when the tab is shown.
    pub fn reconnected(&mut self, cx: &mut Context<Self>) {
        self.ask_capabilities = true;
        if self.scan.wants_keys() {
            self.start_scan(cx);
        }
        let shown = self.shown;
        self.editor
            .update(cx, |editor, cx| editor.reconnected(shown, cx));
        self.set_shown(shown, cx);
    }

    fn load_capabilities(&mut self, cx: &mut Context<Self>) {
        let (manager, id) = (self.manager.clone(), self.key.connection_id.clone());
        let job = self
            .runtime
            .spawn(async move { manager.driver(&id).await?.kv_capabilities().await });
        cx.spawn(async move |this, cx| {
            let found = job.await;
            this.update(cx, |this, cx| {
                // An unknown server may have it.
                this.has_json = !matches!(&found, Ok(Ok(features)) if !features.json);
                let field_ttl = matches!(found, Ok(Ok(features)) if features.hash_field_ttl);
                this.editor.update(cx, |editor, cx| {
                    editor.field_ttl = field_ttl;
                    cx.notify();
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // -------------------------------------------------------------------------
    // Scanning
    // -------------------------------------------------------------------------

    fn stop_job(&mut self) {
        if let Some(job) = self.scan_abort.take() {
            job.abort();
        }
        self.scan_task = None;
    }

    /// Scans from the start for what the search box and the type filter say.
    pub(super) fn start_scan(&mut self, cx: &mut Context<Self>) {
        self.search(self.scan.type_filter.clone(), cx);
    }

    fn search(&mut self, kv_type: Option<KvType>, cx: &mut Context<Self>) {
        self.search_task = None;
        let pattern = search_pattern(&self.search.read(cx).value());
        if self.scan.start(pattern, kv_type) {
            self.scroll_to_top();
            self.update_rows();
        }
        self.run(cx);
    }

    fn press_scan(&mut self, cx: &mut Context<Self>) {
        match self.scan.press(Instant::now()) {
            Press::Start => self.start_scan(cx),
            Press::Stop => {
                self.scan.stop(Instant::now());
                self.run(cx);
            }
            Press::Nothing => {}
        }
    }

    pub fn loaded_keys(&self) -> impl Iterator<Item = &KvBytes> {
        self.scan.list.names()
    }

    pub(super) fn load_more(&mut self, keys: usize, cx: &mut Context<Self>) {
        self.scan.load_more(keys);
        self.run(cx);
    }

    pub(super) fn retry(&mut self, cx: &mut Context<Self>) {
        self.scan.retry();
        self.run(cx);
    }

    /// Ends the current job and starts the one that `scan` asks for, if any.
    pub(super) fn run(&mut self, cx: &mut Context<Self>) {
        self.stop_job();
        cx.notify();
        let Some((ticket, request)) = self.scan.request() else {
            return;
        };
        let manager = self.manager.clone();
        let (id, database) = (self.key.connection_id.clone(), self.key.database.clone());
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&id).await?;
            driver.kv_scan(&database, request).await
        });
        self.scan_abort = Some(job.abort_handle());
        self.scan_task = Some(cx.spawn(async move |this, cx| {
            let page = match job.await {
                Ok(page) => page.map_err(|e| e.to_string()),
                Err(e) => Err(trf!("Background scan failed: {err}", err = e)),
            };
            this.update(cx, |this, cx| this.finish_page(ticket, page, cx))
                .ok();
        }));
    }

    fn finish_page(
        &mut self,
        ticket: u64,
        page: Result<KvScanPage, String>,
        cx: &mut Context<Self>,
    ) {
        let loaded = self.scan.finish(ticket, page, Instant::now());
        cx.notify();
        match loaded {
            Loaded::Nothing => return,
            Loaded::Restarted => return self.run(cx),
            Loaded::Added => {}
            Loaded::Replaced => self.scroll_to_top(),
        }
        self.update_rows();
        self.run(cx);
    }

    // -------------------------------------------------------------------------
    // Selection
    // -------------------------------------------------------------------------

    /// Shows the value of `key`. Edits of another key are saved or dropped first.
    pub(super) fn select_key(&mut self, key: KvBytes, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_ref() == Some(&key) {
            // Back on the key that a running save keeps open.
            self.dialogs.take_waiting();
        } else {
            self.leave(Leave::Select(Some(key)), window, cx);
        }
        cx.notify();
    }

    pub(super) fn leave(&mut self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        // Typed text that changes nothing needs no question.
        self.editor.update(cx, |editor, cx| editor.input_left(cx));
        let editor = self.editor.read(cx);
        let (saving, has_edits) = (editor.saving(), editor.has_edits());
        self.dialogs.wait(leave);
        if saving {
            // It goes on after the save, see `on_editor_event`.
        } else if has_edits {
            self.asking = true;
            self.dialog_focus.focus(window, cx);
            cx.emit(HoistedModalChanged);
        } else {
            self.go_on(window, cx);
        }
    }

    /// Leaves. Nothing asks again: the edits are saved, or the user drops them.
    fn go_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.dialogs.take_waiting() {
            Some(Leave::Select(key)) => {
                let name = key.as_ref().map(KvBytes::display);
                self.selected = key.clone();
                self.editor.update(cx, |editor, cx| editor.set_key(key, cx));
                cx.emit(KeyValueViewEvent::SelectionChanged(name));
            }
            Some(Leave::Act(action, key)) => {
                self.drop_edits(cx);
                self.open_dialog(action, Some(key), window, cx);
            }
            Some(Leave::DeleteMatching(pattern)) => {
                self.drop_edits(cx);
                self.open_delete_matching(pattern, window, cx);
            }
            Some(Leave::Refresh) => self.editor.update(cx, |editor, cx| editor.reload(cx)),
            None => {}
        }
        cx.notify();
    }

    fn drop_edits(&mut self, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            if editor.has_edits() {
                editor.discard(cx);
            }
        });
    }

    /// Stays with the selected key.
    fn stop_leaving(&mut self, cx: &mut Context<Self>) {
        if let Some(Leave::Select(_)) = self.dialogs.take_waiting() {
            self.cursor = self.selected.clone().map(RowId::Key);
            self.update_rows();
        }
        if std::mem::take(&mut self.asking) {
            cx.emit(HoistedModalChanged);
        }
        cx.notify();
    }

    /// The answer of the dialog: `Some(true)` saves, `Some(false)` drops the edits, `None` stays.
    fn answer(&mut self, save: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        self.list_focus.focus(window, cx);
        if save.is_none() {
            return self.stop_leaving(cx);
        }
        self.asking = false;
        cx.emit(HoistedModalChanged);
        if save == Some(true) {
            self.editor.update(cx, |editor, cx| editor.save(cx));
        } else {
            self.go_on(window, cx);
        }
    }

    fn on_editor_event(
        &mut self,
        _: &Entity<KeyValueEditor>,
        event: &KeyValueEditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            KeyValueEditorEvent::OpenInQuery(command) => {
                cx.emit(KeyValueViewEvent::OpenInQuery(command.clone()));
            }
            KeyValueEditorEvent::RefreshAsked => self.leave(Leave::Refresh, window, cx),
            KeyValueEditorEvent::Loaded(info) => {
                if self.scan.list.update(info.clone(), Instant::now()) {
                    self.update_rows();
                }
            }
            KeyValueEditorEvent::Gone(key) => {
                if self.scan.list.get(key).is_some() {
                    self.scan.list.remove(key);
                    self.update_rows();
                    cx.emit(KeyValueViewEvent::KeyspaceChanged);
                }
            }
            KeyValueEditorEvent::Saved => {
                if let Some(key) = self.selected.clone() {
                    // A key without its last element is gone, see `Gone`.
                    let list = self.scan.list.get(&key).is_none();
                    cx.emit(KeyValueViewEvent::KeysChanged { keys: vec![key], list });
                }
                // The save has read the value again.
                if self.dialogs.waiting() == Some(&Leave::Refresh) {
                    self.dialogs.take_waiting();
                } else {
                    self.go_on(window, cx);
                }
            }
            KeyValueEditorEvent::NothingToSave => self.go_on(window, cx),
            KeyValueEditorEvent::NotSaved => self.stop_leaving(cx),
        }
        cx.notify();
    }

    /// Whether closing the tab would lose edits.
    pub fn has_edits(&self, cx: &App) -> bool {
        self.editor.read(cx).has_edits()
    }

    pub fn saving(&self, cx: &App) -> bool {
        let dialog = self.dialogs.current().and_then(TabDialog::key);
        self.editor.read(cx).saving() || dialog.is_some_and(|d| d.running)
    }

    pub fn has_dialog(&self) -> bool {
        self.asking || self.dialogs.is_open() || self.export.dialog().is_some()
    }

    pub fn focus_dialog(&self, window: &mut Window, cx: &mut App) {
        if let Some(dialog) = self.export.dialog() {
            return dialog.read(cx).first_focus().focus(window, cx);
        }
        match self.dialogs.current() {
            Some(dialog) if !self.asking => dialog.focus_first(window, cx),
            _ => self.dialog_focus.focus(window, cx),
        }
    }

    /// The open dialog, for [`crate::panes::Shell`] to draw.
    pub fn render_dialog(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        self.render_leave_dialog(entity, window, cx)
            .or_else(|| self.render_key_dialog(entity, window, cx))
            .or_else(|| self.render_delete_matching(entity, window, cx))
            .or_else(|| Some(self.export.dialog()?.into_any_element()))
    }

    // -------------------------------------------------------------------------
    // Export
    // -------------------------------------------------------------------------

    /// The pattern of the search box.
    fn current_pattern(&self, cx: &App) -> String {
        search_pattern(&self.search.read(cx).value())
    }

    pub fn can_export(&self) -> bool {
        !self.export.running() && !self.has_dialog()
    }

    pub fn exporting(&self) -> bool {
        self.export.running()
    }

    /// Opens the Export dialog for `pattern`, or for the current search.
    pub fn request_export(
        &mut self,
        pattern: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_export() {
            return;
        }
        self.dialogs.drop_waiting_dialog();
        self.export_pattern = pattern.unwrap_or_else(|| self.current_pattern(cx));
        let source = self.export_source();
        self.export.open(source, window, cx);
    }

    fn export_source(&self) -> Option<ExportSource> {
        let engine = self.connection.engine;
        let (database, name) = (&self.key.database, &self.connection.name);
        Some(ExportSource {
            origin: ExportOrigin::Keys {
                pattern: self.export_pattern.clone(),
            },
            engine,
            subtitle: format!("{database} · {name} ({})", engine.spec().label),
            columns: Vec::new(),
            rows: Vec::new(),
            structure: None,
            manager: self.manager.clone(),
            connection_id: self.key.connection_id.clone(),
            database: database.clone(),
            runtime: self.runtime.clone(),
        })
    }

    /// The question before the edits are left.
    fn render_leave_dialog(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let key = self.selected.as_ref().filter(|_| self.asking)?;
        let p = palette(cx);
        let editor = self.editor.read(cx);
        let changes = match editor.edit_count() {
            1 => tr("1 change not saved.").to_string(),
            count => trf!("{count} changes not saved.", count = count),
        };
        // Nobody saves what is deleted next.
        let deletes = self.dialogs.waiting().is_some_and(Leave::deletes);
        let block = editor.save_block().filter(|_| !deletes);
        let answer = |save: Option<bool>| {
            let view = entity.downgrade();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| this.answer(save, window, cx))
                    .ok();
            }
        };
        let body = div()
            .p(ui_rem(18.))
            .flex()
            .flex_col()
            .gap_2()
            .type_role(TypeRole::Body)
            .child(
                div()
                    .font_family(mono_font(cx))
                    .truncate()
                    .child(cell_text(key)),
            )
            .child(
                div()
                    .text_color(rgb(p.muted))
                    .child(changes),
            )
            .children(block.map(|block| div().text_color(rgb(p.warning)).child(block.message())));
        let buttons = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost_button("kv-leave-stay", tr("Stay"), None)
                    .size(ButtonSize::Dialog)
                    .on_click(answer(None)),
            )
            .child(
                danger_button("kv-leave-discard", tr("Discard"), None)
                    .size(ButtonSize::Dialog)
                    .on_click(answer(Some(false))),
            )
            .when(!deletes, |d| {
                d.child(
                    primary_button("kv-leave-save", tr("Save"), None)
                        .size(ButtonSize::Dialog)
                        .disabled(block.is_some())
                        .on_click(answer(Some(true))),
                )
            });
        let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, false, false);
        let close = entity.downgrade();
        Some(
            modal_shell(
                "kv-leave-dialog",
                size,
                window.viewport_size(),
                policy,
                allow_esc,
                move |window, cx| {
                    close
                        .update(cx, |this, cx| this.answer(None, window, cx))
                        .ok();
                },
                match deletes {
                    true => tr("Discard changes to this key?"),
                    false => tr("Save changes to this key?"),
                },
                None,
                body,
                None,
                buttons,
                cx,
            )
            .on_action(|_: &CommitStaged, _, _| {})
            .on_action(|_: &UndoStaged, _, _| {})
            .track_focus(&self.dialog_focus)
            .focus_trap("kv-leave-dialog-trap", &self.dialog_focus)
            .into_any_element(),
        )
    }

    pub(super) fn type_filter_label(&self) -> Option<&'static str> {
        let filter = self.scan.type_filter.as_ref()?;
        let (label, _) = type_filters(true).find(|(_, kv_type)| kv_type == filter)?;
        Some(label)
    }

    fn set_type_filter(&mut self, kv_type: Option<KvType>, cx: &mut Context<Self>) {
        self.search(kv_type, cx);
    }

    /// The TTL as text. One that counts down is painted again in a second: a hidden tab does not
    /// render, so it stops asking.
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

    // -------------------------------------------------------------------------
    // Rendering
    // -------------------------------------------------------------------------

    fn render_toolbar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let scanning = self.scan.running();
        let filter = self.scan.type_filter.clone();
        let filter_label = self.type_filter_label().unwrap_or(tr("All types"));
        let (view, has_json) = (cx.entity().downgrade(), self.has_json);
        let type_menu = outline_button("kv-type", filter_label, None)
            .dropdown_caret(true)
            .accessibility_label(trf!("Key type: {type_name}", type_name = filter_label))
            .dropdown_menu(move |menu, _, _| {
                let item = |label: &'static str, kv_type: Option<KvType>| {
                    let view = view.clone();
                    MenuItem::new(label)
                        .checked(kv_type == filter)
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| this.set_type_filter(kv_type.clone(), cx))
                                .ok();
                        })
                };
                type_filters(has_json).fold(
                    menu.item(item(tr("All types"), None)),
                    |menu, (label, kv_type)| menu.item(item(label, Some(kv_type))),
                )
            });
        // One button with two states: it keeps its place, width and focus.
        let scan = MantaButton::new("kv-scan").w(ui_rem(78.));
        let scan = if scanning {
            scan.label(tr("Stop")).icon(IconName::Square).outline()
        } else {
            scan.label(tr("Scan")).icon(IconName::Play).primary()
        };
        let block = self.action_block(None, cx);
        let new_key = outline_button("kv-new-key", tr("Key"), Some(IconName::Plus))
            .accessibility_label(tr("New key"))
            .tooltip(block.unwrap_or(tr("New key")))
            .disabled(block.is_some())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.start_action(KeyAction::New, None, window, cx);
            }));
        let export = icon_button("kv-export", IconName::Download, tr("Export…"))
            .size(ButtonSize::IconSm)
            .disabled(!self.can_export())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.request_export(None, window, cx);
            }));
        let block = self.delete_block(&self.current_pattern(cx), cx);
        let delete = icon_button("kv-delete-all", IconName::Trash, tr("Delete matching keys…"))
            .size(ButtonSize::IconSm)
            .tooltip(block.unwrap_or(tr("Delete matching keys…")))
            .disabled(block.is_some())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.start_delete_matching(this.current_pattern(cx), window, cx);
            }));
        let modes = [(true, mark("Tree")), (false, mark("List"))].map(|(tree, label)| {
            MantaButton::new(label)
                .label(tr(label))
                .ghost()
                .selected(self.tree == tree)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_tree(tree, cx);
                }))
        });
        div()
            .flex_none()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.sidebar))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .flex_1()
                    .min_w(ui_rem(120.))
                    .font_family(mono_font(cx))
                    .child(
                        Input::new(&self.search)
                            .manta_input(InputSize::Regular)
                            .prefix(Icon::new(IconName::Search).size(ui_rem(14.))),
                    ),
            )
            .child(type_menu)
            .child(scan.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.press_scan(cx))))
            .child(
                icon_button("kv-refresh", IconName::RefreshCw, tr("Refresh"))
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_scan(cx))),
            )
            .child(new_key)
            .child(export)
            .child(delete)
            .child(segmented_switch(p, modes))
    }
}

impl Render for KeyValueView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.show_asked(window, cx);
        let p = palette(cx);
        let scale = ui_scale_factor(cx);
        let list = self.render_list(&p, window, cx);
        div()
            .size_full()
            .key_context(KEY_VALUE)
            .on_action(cx.listener(|this, _: &CommitStaged, _, cx| {
                this.editor.update(cx, |editor, cx| editor.save(cx));
            }))
            .on_action(cx.listener(|this, _: &UndoStaged, _, cx| {
                this.editor.update(cx, |editor, cx| editor.undo(cx));
            }))
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(self.render_toolbar(&p, cx))
            .child(
                div().relative().flex_1().min_h_0().child(
                    h_resizable("kv-split")
                        .with_state(&self.split)
                        .child(
                            resizable_panel()
                                .size(px(LIST_WIDTH * scale))
                                .size_range(px(LIST_MIN_WIDTH * scale)..Pixels::MAX)
                                .child(list),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(DETAIL_MIN_WIDTH * scale)..Pixels::MAX)
                                .child(self.editor.clone()),
                        ),
                )
                .children(self.export.render_toast(cx)),
            )
            .children(self.export.render_strip(cx))
    }
}
