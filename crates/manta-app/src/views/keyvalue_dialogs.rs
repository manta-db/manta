//! The menu of a key and the dialogs for a new key, rename, TTL and delete. What they send is in
//! `manta_app::keyvalue::action`.

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use std::time::Instant;

use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState, Paste, Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_edit::classify_change;
use manta_app::keyvalue::action::{
    KeyAction, NewKey, TtlUnit, copied_name, expiry, failure, name_format, name_text, parse_name,
    parse_ttl, paste_refusal, read_command,
};
use manta_app::keyvalue::dialogs::{DialogId, KeyFacts, KeyNow, Leave, refresh_after};
use manta_app::keyvalue::keys::{KeyTtl, RowId};
use manta_app::keyvalue::staged::{TextFormat, parse_text, show_text};
use manta_app::keyvalue::type_filters;
use manta_app::keyvalue::value::cell_text;
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::chrome::{
    ModalKind, ModalSize, TypeStyleExt as _, modal_shell, modal_spec, segmented_switch, ui_rem,
};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, danger_button, env_dot, ghost_button, outline_button,
    primary_button,
};
use manta_app::ui::menu::{Menu, MenuItem};
use manta_app::ui::shortcuts::{CommitStaged, UndoStaged};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::MantaError;
use manta_core::connection::ConnectionConfig;
use manta_core::driver::DriverProvider as _;
use manta_core::keyvalue::{KvApplyOutcome, KvBytes, KvKeyChange, KvKeyInfo, KvOp, KvType};

use crate::views::HoistedModalChanged;
use crate::views::keyvalue_delete::PatternDialog;
use crate::views::keyvalue_list::type_badge;
use crate::views::keyvalue_view::{KeyValueView, KeyValueViewEvent};

/// The open dialog of a tab.
pub(super) enum TabDialog {
    Key(Box<KeyDialog>),
    DeleteMatching(Box<PatternDialog>),
}

impl TabDialog {
    pub(super) fn focus_first(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::Key(dialog) => dialog.focus_first(window, cx),
            Self::DeleteMatching(dialog) => dialog.focus_first(window, cx),
        }
    }

    pub(super) fn key(&self) -> Option<&KeyDialog> {
        match self {
            Self::Key(dialog) => Some(dialog),
            Self::DeleteMatching(_) => None,
        }
    }

    fn key_mut(&mut self) -> Option<&mut KeyDialog> {
        match self {
            Self::Key(dialog) => Some(dialog),
            Self::DeleteMatching(_) => None,
        }
    }
}

/// The open dialog of an action.
pub(super) struct KeyDialog {
    action: KeyAction,
    /// Empty for a new key.
    key: KvBytes,
    /// Of a new key, only the chosen type.
    facts: KeyFacts,
    /// When the key expires now.
    expiry: Option<String>,
    /// As it was when the dialog opened: another server must not get the change.
    connection: ConnectionConfig,

    name: Entity<InputState>,
    name_format: TextFormat,
    /// The name of a hash field or a stream field.
    field: Entity<InputState>,
    score: Entity<InputState>,
    entry_id: Entity<InputState>,
    text: Entity<TextareaState>,
    format: TextFormat,
    ttl: Entity<InputState>,
    unit: TtlUnit,

    pub(super) running: bool,
    error: Option<String>,
    /// What trying again does, after a try that may have worked although its answer never came.
    maybe_done: Option<&'static str>,
    /// A try was sent, so what the tab shows may be old.
    tried: bool,
    focus: FocusHandle,
    cancel_focus: FocusHandle,
    /// Asks the server for `facts`.
    _facts: Option<Task<()>>,
    _input_events: Vec<Subscription>,
}

impl KeyDialog {
    fn focus_first(&self, window: &mut Window, cx: &mut App) {
        match self.action {
            KeyAction::New | KeyAction::Rename => {
                self.name.update(cx, |s, cx| s.focus(window, cx));
            }
            KeyAction::Ttl => self.ttl.update(cx, |s, cx| s.focus(window, cx)),
            KeyAction::Delete => self.cancel_focus.focus(window, cx),
        }
    }

    /// What the form asks for.
    fn change(&self, cx: &App) -> Result<KvKeyChange, String> {
        let name = self.name.read(cx).value();
        let ttl = self.ttl.read(cx).value();
        let op = match self.action {
            KeyAction::New => {
                return NewKey {
                    name: &name,
                    name_format: self.name_format,
                    kv_type: &self.facts.kv_type,
                    field: &self.field.read(cx).value(),
                    score: &self.score.read(cx).value(),
                    id: &self.entry_id.read(cx).value(),
                    format: self.format,
                    text: &self.text.read(cx).value(),
                    ttl: &ttl,
                    unit: self.unit,
                }
                .change();
            }
            KeyAction::Rename => {
                let to = parse_name(self.name_format, &name)?;
                if to == self.key {
                    return Err(tr("The key has this name already.").into());
                }
                KvOp::Rename { to }
            }
            KeyAction::Ttl => KvOp::SetTtl {
                ttl_ms: Some(parse_ttl(&ttl, self.unit)?),
            },
            KeyAction::Delete => KvOp::DeleteKey,
        };
        Ok(self.on_key(op))
    }

    fn on_key(&self, op: KvOp) -> KvKeyChange {
        KvKeyChange {
            key: self.key.clone(),
            expected: Some(self.facts.kv_type.clone()),
            ops: vec![op],
        }
    }

    /// Shows why nothing was sent.
    fn refuse(&mut self, error: String) {
        self.error = failure(None, Err(error), &mut self.maybe_done);
    }

    fn set_name_format(&mut self, format: TextFormat, window: &mut Window, cx: &mut App) {
        let input = self.name.read(cx).value();
        let text = parse_text(self.name_format, &input).and_then(|name| name_text(format, &name));
        match text {
            Ok(text) => {
                self.name_format = format;
                self.name.update(cx, |s, cx| s.set_value(text, window, cx));
            }
            Err(error) => self.refuse(error),
        }
    }

    fn set_format(&mut self, format: TextFormat, window: &mut Window, cx: &mut App) {
        let input = self.text.read(cx).value();
        let text = match &*input {
            "" => Ok(String::new()),
            input => parse_text(self.format, input).and_then(|value| show_text(format, &value)),
        };
        match text {
            Ok(text) => {
                self.format = format;
                self.text.update(cx, |s, cx| s.set_value(text, window, cx));
            }
            Err(error) => self.refuse(error),
        }
    }
}

/// Why the clipboard cannot be pasted into a box with one line.
pub(super) fn clipboard_refusal(cx: &App) -> Option<&'static str> {
    paste_refusal(&cx.read_from_clipboard()?.text()?)
}

/// The actions on `key`, for the header and for a row. The menu asks the view when it opens.
pub(super) fn key_menu(
    view: WeakEntity<KeyValueView>,
    key: KvBytes,
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
    move |menu, _, cx| {
        let state = view.read_with(cx, |view, cx| {
            (view.key_info(&key, cx), view.action_block(Some(&key), cx))
        });
        let Ok((info, block)) = state else {
            return menu;
        };
        let action = |label: &'static str, icon: IconName, action: KeyAction| {
            let (view, key) = (view.clone(), key.clone());
            MenuItem::new(label)
                .icon(icon)
                .disabled(info.is_none() || block.is_some())
                .on_click(move |_, window, cx| {
                    view.update(cx, |view, cx| {
                        view.start_action(action, Some(key.clone()), window, cx);
                    })
                    .ok();
                })
        };
        let copy = |label: &'static str, text: Option<String>| {
            MenuItem::new(label)
                .icon(IconName::Copy)
                .disabled(text.is_none())
                .on_click(move |_, _, cx| {
                    if let Some(text) = text.clone() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                })
        };
        let command = info.as_ref().map(|info| read_command(&key, &info.kv_type));
        let query = {
            let (view, command) = (view.clone(), command.clone());
            MenuItem::new(tr("Open in Query"))
                .icon(IconName::SquareCode)
                .disabled(command.is_none())
                .on_click(move |_, _, cx| {
                    if let Some(command) = command.clone() {
                        view.update(cx, |_, cx| {
                            cx.emit(KeyValueViewEvent::OpenInQuery(command));
                        })
                        .ok();
                    }
                })
        };
        let menu = match block {
            Some(why) => menu.label(why).separator(),
            None => menu,
        };
        menu.item(action(tr("Rename…"), IconName::Pencil, KeyAction::Rename))
            .item(action(tr("Edit TTL…"), IconName::Clock, KeyAction::Ttl))
            .separator()
            .item(copy(tr("Copy name"), Some(copied_name(&key))))
            .item(copy(tr("Copy as command"), command))
            .item(query)
            .separator()
            .item(action(tr("Delete key…"), IconName::Trash, KeyAction::Delete))
    }
}

/// What the screen knows of a key, and the actions on it.
impl KeyValueView {
    fn key_dialog(&self) -> Option<&KeyDialog> {
        self.dialogs.current()?.key()
    }

    fn key_dialog_mut(&mut self) -> Option<&mut KeyDialog> {
        self.dialogs.current_mut()?.key_mut()
    }

    /// The dialog that asked, if it is still open.
    fn asking_key_dialog(&mut self, id: DialogId) -> Option<&mut KeyDialog> {
        self.dialogs.get_mut(id)?.key_mut()
    }

    /// The type and TTL of `key` as they are shown: of the selected key on the right side, of
    /// another one in the list.
    pub(super) fn key_info(&self, key: &KvBytes, cx: &App) -> Option<KvKeyInfo> {
        let now = Instant::now();
        let selected = self.selected.as_ref() == Some(key);
        let shown = selected
            .then(|| self.editor.read(cx).shown_type(now))
            .flatten();
        let (kv_type, ttl) = shown.or_else(|| {
            let info = self.scan.list.get(key)?;
            Some((info.kv_type.clone(), self.scan.list.ttl_at(key, now)))
        })?;
        Some(KvKeyInfo {
            key: key.clone(),
            kv_type,
            ttl_ms: match ttl {
                KeyTtl::Persistent => None,
                KeyTtl::Remaining(ms) => Some(ms),
                KeyTtl::Expired => Some(0),
            },
        })
    }

    /// Why `key` cannot be changed now, or with `None` why no key can be added.
    pub(super) fn action_block(&self, key: Option<&KvBytes>, cx: &App) -> Option<&'static str> {
        let editor = self.editor.read(cx);
        if key.is_some() && key == self.selected.as_ref() {
            editor.action_block()
        } else {
            editor.write_block()
        }
    }

    /// Opens the dialog of `action`. Edits of the same key are saved or dropped first.
    pub(super) fn start_action(
        &mut self,
        action: KeyAction,
        key: Option<KvBytes>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_dialog() || self.action_block(key.as_ref(), cx).is_some() {
            return;
        }
        match key {
            Some(key) if self.selected.as_ref() == Some(&key) => {
                self.leave(Leave::Act(action, key), window, cx);
            }
            key => self.open_dialog(action, key, window, cx),
        }
    }

    pub(super) fn open_dialog(
        &mut self,
        action: KeyAction,
        key: Option<KvBytes>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let info = match key {
            None => KvKeyInfo {
                key: KvBytes(Vec::new()),
                kv_type: KvType::String,
                ttl_ms: None,
            },
            // A key that is gone has none.
            Some(key) => match self.key_info(&key, cx) {
                Some(info) => info,
                None => return,
            },
        };
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let name = input(tr("e.g. user:42"));
        let field = input(tr("Field name"));
        let score = input("e.g. 1.5");
        let entry_id = input(tr("Empty: the server chooses"));
        let ttl = input(match action {
            KeyAction::New => tr("Empty: no expiry"),
            KeyAction::Rename | KeyAction::Ttl | KeyAction::Delete => "e.g. 30",
        });
        let text = cx.new(|cx| TextareaState::new(window, cx));
        let name_format = name_format(&info.key);
        let shown_name = name_text(name_format, &info.key).unwrap_or_default();
        name.update(cx, |s, cx| s.set_value(shown_name, window, cx));

        let mut input_events: Vec<_> = [&name, &field, &score, &entry_id, &ttl]
            .into_iter()
            .map(|input| cx.subscribe_in(input, window, Self::on_dialog_input))
            .collect();
        input_events.push(cx.subscribe(&text, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.dialog_changed(cx);
            }
        }));

        let selected = self.selected.as_ref() == Some(&info.key);
        let shown_length = selected.then(|| self.editor.read(cx).length()).flatten();
        let ask = action != KeyAction::New && shown_length.is_none();
        let key = info.key.clone();
        let dialog = KeyDialog {
            action,
            key: info.key,
            facts: KeyFacts {
                kv_type: info.kv_type,
                length: shown_length.unwrap_or_default(),
                now: KeyNow::Same,
            },
            expiry: info.ttl_ms.map(|ms| expiry(ms, Local::now())),
            connection: self.connection.clone(),
            name,
            name_format,
            field,
            score,
            entry_id,
            text,
            format: TextFormat::Text,
            ttl,
            unit: TtlUnit::Seconds,
            running: false,
            error: None,
            maybe_done: None,
            tried: false,
            focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            _facts: None,
            _input_events: input_events,
        };
        let Some(id) = self.dialogs.open(TabDialog::Key(Box::new(dialog))) else {
            return;
        };
        let facts = ask.then(|| self.read_facts(id, key, cx));
        if let Some(dialog) = self.asking_key_dialog(id) {
            dialog._facts = facts;
            dialog.focus_first(window, cx);
        }
        cx.emit(HoistedModalChanged);
    }

    /// Asks the server whether `key` is still what the list shows.
    fn read_facts(&self, dialog: DialogId, key: KvBytes, cx: &mut Context<Self>) -> Task<()> {
        let manager = self.manager.clone();
        let (id, database) = (self.key.connection_id.clone(), self.key.database.clone());
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&id).await?;
            driver.kv_describe(&database, &key).await
        });
        cx.spawn(async move |this, cx| {
            let read = job.await.unwrap_or_else(|e| {
                Err(MantaError::Connection(trf!("Background read failed: {err}", err = e)))
            });
            this.update(cx, |this, cx| this.finish_facts(dialog, read, cx))
                .ok();
        })
    }

    fn finish_facts(
        &mut self,
        id: DialogId,
        read: Result<Option<(KvKeyInfo, Option<u64>)>, MantaError>,
        cx: &mut Context<Self>,
    ) {
        // What was sent stays on the screen.
        let Some(dialog) = self.asking_key_dialog(id).filter(|dialog| !dialog.tried) else {
            return;
        };
        match read {
            Ok(read) => {
                let ttl_ms = read.as_ref().and_then(|(info, _)| info.ttl_ms);
                dialog.facts.check(read);
                if dialog.facts.now == KeyNow::Same {
                    dialog.expiry = ttl_ms.map(|ms| expiry(ms, Local::now()));
                }
            }
            Err(error) => dialog.refuse(error.to_string()),
        }
        cx.emit(HoistedModalChanged);
    }

    fn on_dialog_input(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => self.dialog_changed(cx),
            InputEvent::PressEnter { .. } => {
                let Some(dialog) = self.key_dialog() else {
                    return;
                };
                // Elsewhere in the form for a new key, the value may not be typed yet.
                if dialog.action != KeyAction::New || *input == dialog.ttl {
                    self.submit(window, cx);
                }
            }
            InputEvent::Focus | InputEvent::Blur => {}
        }
    }

    fn dialog_changed(&mut self, cx: &mut Context<Self>) {
        // The warning about an unknown result stays.
        if let Some(dialog) = self.key_dialog_mut().filter(|d| d.maybe_done.is_none()) {
            dialog.error = None;
        }
        cx.emit(HoistedModalChanged);
    }

    fn update_dialog(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut KeyDialog, &mut App),
    ) {
        self.dialog_changed(cx);
        if let Some(dialog) = self.key_dialog_mut().filter(|dialog| !dialog.running) {
            change(dialog, cx);
        }
    }

    /// Closes the dialog without a change, unless one is on its way.
    fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.key_dialog().is_some_and(|dialog| dialog.running) {
            return;
        }
        let closed = self.dialogs.id().and_then(|id| self.dialogs.close(id));
        let Some(TabDialog::Key(dialog)) = closed else {
            return;
        };
        self.list_focus.focus(window, cx);
        cx.emit(HoistedModalChanged);
        // The key is on the old server, and the list is for the new one.
        if classify_change(&dialog.connection, &self.connection, false).details {
            return;
        }
        let refresh = refresh_after(dialog.action, dialog.tried, dialog.maybe_done.is_some());
        if refresh.keys {
            self.start_scan(cx);
            cx.emit(KeyValueViewEvent::KeyspaceChanged);
        }
        if refresh.value && self.selected == Some(dialog.key) {
            self.leave(Leave::Refresh, window, cx);
        }
    }

    /// Closes the dialog of a key that was replaced, and shows the key as it is now.
    fn refresh_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.key_dialog() else {
            return;
        };
        let (key, now) = (dialog.key.clone(), dialog.facts.now.clone());
        let changed = classify_change(&dialog.connection, &self.connection, false).details;
        self.close_dialog(window, cx);
        // The key is on the old server, and the list is for the new one.
        if changed {
            return;
        }
        match now {
            KeyNow::Same => return,
            KeyNow::Replaced(info) => {
                self.scan.list.update(info, Instant::now());
            }
            KeyNow::Gone => {
                self.scan.list.remove(&key);
                cx.emit(KeyValueViewEvent::KeyspaceChanged);
            }
        }
        self.scan.key_changed(Instant::now());
        self.run(cx);
        self.update_rows();
        if self.selected == Some(key) {
            self.leave(Leave::Refresh, window, cx);
        }
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.key_dialog() {
            let change = dialog.change(cx);
            self.send_action(change, window, cx);
        }
    }

    fn remove_ttl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.key_dialog() {
            let change = dialog.on_key(KvOp::SetTtl { ttl_ms: None });
            self.send_action(Ok(change), window, cx);
        }
    }

    /// Sends what the open dialog asks for, once.
    fn send_action(
        &mut self,
        change: Result<KvKeyChange, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = match self.key_dialog() {
            Some(dialog) if dialog.running || dialog.facts.now != KeyNow::Same => return,
            Some(dialog) => (dialog.action != KeyAction::New).then(|| dialog.key.clone()),
            None => return,
        };
        let block = self.action_block(key.as_ref(), cx);
        let writer = self.editor.read(cx).writer.clone();
        let (Some(id), Some(dialog)) = (self.dialogs.id(), self.key_dialog_mut()) else {
            return;
        };
        cx.emit(HoistedModalChanged);
        let change = match (block, change) {
            (Some(why), _) => return dialog.refuse(why.into()),
            (None, Err(error)) => return dialog.refuse(error),
            (None, Ok(change)) => change,
        };
        (dialog.running, dialog.tried) = (true, true);
        let answer = writer.apply(dialog.connection.clone(), change.clone(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(outcome) = answer.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.finish_action(id, change, outcome, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_action(
        &mut self,
        id: DialogId,
        change: KvKeyChange,
        outcome: Result<KvApplyOutcome, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(HoistedModalChanged);
        if outcome != Ok(KvApplyOutcome::Applied) {
            if let Some(dialog) = self.asking_key_dialog(id) {
                dialog.running = false;
                dialog.error = failure(Some(&change), outcome, &mut dialog.maybe_done);
            }
            return;
        }
        let Some(TabDialog::Key(dialog)) = self.dialogs.close(id) else {
            return;
        };
        self.list_focus.focus(window, cx);
        // The key is on the old server, and the list is for the new one.
        if !classify_change(&dialog.connection, &self.connection, false).details {
            self.show_change(change, dialog.facts.kv_type, window, cx);
            // An earlier try, perhaps with another name, may have worked too.
            if dialog.maybe_done.is_some() {
                self.start_scan(cx);
            }
        }
    }

    /// Follows an applied change without a new scan.
    fn show_change(
        &mut self,
        change: KvKeyChange,
        kv_type: KvType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let new_ttl = change.ops.iter().find_map(|op| match op {
            KvOp::SetTtl { ttl_ms } => Some(*ttl_ms),
            _ => None,
        });
        let is_new = change.expected.is_none();
        let to = change.ops.iter().find_map(|op| match op {
            KvOp::Rename { to } => Some(to.clone()),
            _ => None,
        });
        let key = change.key;
        let changed = std::iter::once(key.clone()).chain(to.clone()).collect();
        cx.emit(KeyValueViewEvent::KeysChanged { keys: changed, list: true });
        let was_selected = self.selected.as_ref() == Some(&key);
        let known = self.key_info(&key, cx).filter(|_| !is_new);
        let known = known.and_then(|info| info.ttl_ms);
        let info = |key: &KvBytes| KvKeyInfo {
            key: key.clone(),
            kv_type: kv_type.clone(),
            ttl_ms: new_ttl.unwrap_or(known),
        };
        let list = &mut self.scan.list;
        let listed = list.get(&key).is_some();
        // The key that now has a new value behind its name.
        let made = if is_new {
            list.add(info(&key), now);
            self.cursor = Some(RowId::Key(key.clone()));
            Some(key)
        } else if let Some(to) = to {
            list.remove(&key);
            if listed {
                list.add(info(&to), now);
            }
            if self.cursor == Some(RowId::Key(key)) {
                self.cursor = Some(RowId::Key(to.clone()));
            }
            Some(to)
        } else if new_ttl.is_some() {
            list.update(info(&key), now);
            None
        } else {
            list.remove(&key);
            None
        };
        self.scan.key_changed(now);
        self.run(cx);
        if made.is_some() || new_ttl.is_none() {
            cx.emit(KeyValueViewEvent::KeyspaceChanged);
        }
        match made {
            // It had another value, or none.
            Some(made) if self.selected.as_ref() == Some(&made) => {
                self.leave(Leave::Refresh, window, cx);
            }
            Some(made) if is_new || was_selected => {
                self.leave(Leave::Select(Some(made)), window, cx)
            }
            None if was_selected && new_ttl.is_some() => {
                self.leave(Leave::Refresh, window, cx);
            }
            None if was_selected => self.leave(Leave::Select(None), window, cx),
            Some(_) | None => {}
        }
        self.update_rows();
        if let Some(ix) = self.cursor_ix {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    // -------------------------------------------------------------------------
    // Rendering
    // -------------------------------------------------------------------------

    pub(super) fn render_key_dialog(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let dialog = self.key_dialog()?;
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, dialog.running, false);
        let press = |act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let view = entity.downgrade();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| act(this, window, cx)).ok();
            }
        };
        let (title, size) = match dialog.action {
            KeyAction::New => (tr("New key"), ModalSize::Medium),
            KeyAction::Rename => (tr("Rename key"), size),
            KeyAction::Ttl => (tr("Edit TTL"), size),
            KeyAction::Delete => (tr("Delete this key?"), size),
        };
        let changed = dialog.facts.changed();
        let submit = match dialog.action {
            _ if changed.is_some() => primary_button("kv-action-refresh", tr("Refresh"), None),
            KeyAction::New => primary_button("kv-action-submit", tr("Create"), None),
            KeyAction::Rename => primary_button("kv-action-submit", tr("Rename"), None),
            KeyAction::Ttl => primary_button("kv-action-submit", tr("Set TTL"), None),
            KeyAction::Delete => danger_button("kv-action-submit", tr("Delete"), None),
        };
        let can_remove =
            dialog.action == KeyAction::Ttl && dialog.expiry.is_some() && changed.is_none();
        let remove = can_remove.then(|| {
            outline_button("kv-ttl-remove", tr("Remove TTL"), None)
                .size(ButtonSize::Dialog)
                .disabled(dialog.running)
                .on_click(press(Self::remove_ttl))
                .into_any_element()
        });
        let buttons = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost_button("kv-action-cancel", tr("Cancel"), None)
                    .size(ButtonSize::Dialog)
                    .track_focus(&dialog.cancel_focus)
                    .disabled(dialog.running)
                    .on_click(press(Self::close_dialog)),
            )
            .child(
                submit
                    .size(ButtonSize::Dialog)
                    .loading(dialog.running)
                    .on_click(press(match changed {
                        Some(_) => Self::refresh_key,
                        None => Self::submit,
                    })),
            );
        let body = div()
            .id("kv-action-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(ui_rem(18.))
            .flex()
            .flex_col()
            .gap(ui_rem(12.))
            .type_role(TypeRole::Body)
            .when(dialog.action != KeyAction::New, |d| {
                d.child(dialog.render_key(&p, cx))
            })
            .children(match dialog.action {
                KeyAction::New => dialog.render_new(self.has_json, entity, &p, cx),
                KeyAction::Rename => vec![dialog.render_name(tr("New name"), entity, &p, cx)],
                KeyAction::Ttl => vec![dialog.render_ttl(tr("Expire after"), entity, &p, cx)],
                KeyAction::Delete if changed.is_some() => vec![],
                KeyAction::Delete => vec![
                    div()
                        .text_color(rgb(p.muted))
                        .child(tr("This cannot be undone.")),
                ],
            })
            .children(changed.or_else(|| dialog.error.clone()).map(|error| {
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(error)
            }));
        let close = entity.downgrade();
        Some(
            modal_shell(
                "kv-action-dialog",
                size,
                window.viewport_size(),
                policy,
                allow_esc,
                move |window, cx| {
                    close
                        .update(cx, |this, cx| this.close_dialog(window, cx))
                        .ok();
                },
                title,
                Some(env_dot(dialog.connection.env_tag, cx).into_any_element()),
                body,
                remove,
                buttons,
                cx,
            )
            .on_action(|_: &CommitStaged, _, _| {})
            .on_action(|_: &UndoStaged, _, _| {})
            .track_focus(&dialog.focus)
            .focus_trap("kv-action-dialog-trap", &dialog.focus)
            .into_any_element(),
        )
    }
}

impl KeyDialog {
    /// The key that the dialog is about.
    fn render_key(&self, p: &Palette, cx: &App) -> Div {
        let mut facts = vec![self.facts.length.clone()];
        facts.push(self.expiry.clone().unwrap_or(tr("No expiry").into()));
        facts.retain(|fact| !fact.is_empty());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_family(mono_font(cx))
                    .text_size(px(mono_font_size(cx)))
                    .child(cell_text(&self.key)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(type_badge(&self.facts.kv_type, p).flex_none())
                    .child(div().min_w_0().child(facts.join(" · "))),
            )
    }

    /// An input under its label, with what stands at the end of the label's line.
    fn labelled(
        label: &'static str,
        end: Option<Div>,
        input: impl IntoElement,
        p: &Palette,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .min_h(ui_rem(20.))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(label)
                    .children(end),
            )
            .child(input)
    }

    fn input(&self, state: &Entity<InputState>, label: &'static str, cx: &App) -> Div {
        div().flex_1().min_w_0().font_family(mono_font(cx)).child(
            Input::new(state)
                .manta_input(InputSize::Regular)
                .aria_label(label)
                .disabled(self.running),
        )
    }

    /// An input for bytes that are typed as text. It refuses a paste that it would change.
    fn text_input(
        &self,
        state: &Entity<InputState>,
        label: &'static str,
        view: &Entity<KeyValueView>,
        cx: &App,
    ) -> Div {
        let view = view.downgrade();
        self.input(state, label, cx)
            .capture_action(move |_: &Paste, _, cx| {
                let Some(why) = clipboard_refusal(cx) else {
                    return;
                };
                cx.stop_propagation();
                view.update(cx, |view, cx| {
                    view.update_dialog(cx, |dialog, _| dialog.refuse(why.into()));
                })
                .ok();
            })
    }

    /// Buttons of which one is chosen.
    fn choice<T: Copy + PartialEq + 'static>(
        &self,
        items: impl IntoIterator<Item = (T, &'static str)>,
        chosen: T,
        choose: fn(&mut Self, T, &mut Window, &mut App),
        view: &Entity<KeyValueView>,
        p: &Palette,
    ) -> Div {
        let button = |(item, label): (T, &'static str)| {
            let view = view.downgrade();
            MantaButton::new(label)
                .label(tr(label))
                .ghost()
                .selected(item == chosen)
                .disabled(self.running)
                .on_click(move |_, window, cx| {
                    view.update(cx, |view, cx| {
                        view.update_dialog(cx, |dialog, cx| choose(dialog, item, window, cx));
                    })
                    .ok();
                })
        };
        segmented_switch(p, items.into_iter().map(button))
    }

    fn render_name(
        &self,
        label: &'static str,
        view: &Entity<KeyValueView>,
        p: &Palette,
        cx: &App,
    ) -> Div {
        let formats = [(TextFormat::Text, mark("Text")), (TextFormat::Hex, mark("Hex"))];
        let formats = self.choice(formats, self.name_format, Self::set_name_format, view, p);
        let formats = div().id("kv-name-format").child(formats);
        // Line breaks between the bytes of a name in Hex mean nothing.
        let input = match self.name_format {
            TextFormat::Hex => self.input(&self.name, label, cx),
            TextFormat::Text | TextFormat::Json => self.text_input(&self.name, label, view, cx),
        };
        Self::labelled(label, Some(div().child(formats)), input, p)
    }

    fn render_ttl(
        &self,
        label: &'static str,
        view: &Entity<KeyValueView>,
        p: &Palette,
        cx: &App,
    ) -> Div {
        let units = TtlUnit::ALL.map(|unit| (unit, unit.label()));
        let units = self.choice(units, self.unit, |d, unit, _, _| d.unit = unit, view, p);
        let typed = self.ttl.read(cx).value();
        let hint = (!typed.trim().is_empty()).then(|| parse_ttl(&typed, self.unit));
        let (color, hint) = match hint {
            Some(Ok(ms)) => (p.muted, expiry(ms, Local::now())),
            // The dialog shows it already.
            Some(Err(error)) if self.error.as_ref() == Some(&error) => (p.muted, " ".into()),
            Some(Err(error)) => (p.danger, error),
            None => (p.muted, " ".into()),
        };
        let input = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.input(&self.ttl, label, cx))
            .child(units);
        Self::labelled(label, None, input, p).child(
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(color))
                .child(hint),
        )
    }

    fn render_new(
        &self,
        has_json: bool,
        view: &Entity<KeyValueView>,
        p: &Palette,
        cx: &App,
    ) -> Vec<Div> {
        let types = type_filters(has_json).map(|(label, kv_type)| {
            let view = view.downgrade();
            MantaButton::new(label)
                .label(label)
                .ghost()
                .selected(self.facts.kv_type == kv_type)
                .disabled(self.running)
                .on_click(move |_, _, cx| {
                    let kv_type = kv_type.clone();
                    view.update(cx, |view, cx| {
                        view.update_dialog(cx, |dialog, _| dialog.facts.kv_type = kv_type);
                    })
                    .ok();
                })
        });
        let types = div().flex().child(segmented_switch(p, types));
        let line = |label: &'static str, state| {
            Self::labelled(label, None, self.input(state, label, cx), p)
        };
        let field = || {
            let input = self.text_input(&self.field, tr("Field"), view, cx);
            Self::labelled(tr("Field"), None, input, p)
        };
        let more = match self.facts.kv_type {
            KvType::Hash => vec![field()],
            KvType::ZSet => vec![line(tr("Score"), &self.score)],
            KvType::Stream => vec![line(tr("Entry ID"), &self.entry_id), field()],
            KvType::String | KvType::List | KvType::Set | KvType::Json | KvType::Other(_) => vec![],
        };
        let value = match self.facts.kv_type {
            KvType::List => tr("First item"),
            KvType::Set | KvType::ZSet => tr("First member"),
            KvType::Json => tr("Document"),
            KvType::String | KvType::Hash | KvType::Stream | KvType::Other(_) => tr("Value"),
        };
        let formats = (self.facts.kv_type != KvType::Json).then(|| {
            let formats = [
                (TextFormat::Text, mark("Text")),
                (TextFormat::Json, "JSON"),
                (TextFormat::Hex, mark("Hex")),
            ];
            let formats = self.choice(formats, self.format, Self::set_format, view, p);
            div().child(div().id("kv-value-format").child(formats))
        });
        let text = div().h(ui_rem(120.)).font_family(mono_font(cx)).child(
            Textarea::new(&self.text)
                .small()
                .text_size(px(mono_font_size(cx)))
                .h(relative(1.))
                .readonly(self.running)
                .aria_label(value),
        );
        let mut lines = vec![
            self.render_name(tr("Name"), view, p, cx),
            Self::labelled(tr("Type"), None, types, p),
        ];
        lines.extend(more);
        lines.push(Self::labelled(value, formats, text, p));
        lines.push(self.render_ttl("TTL", view, p, cx));
        lines
    }
}
