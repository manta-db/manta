//! The dialog that deletes all keys of a key-value database.

use manta_app::i18n::tr;
use manta_app::trf;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_edit::classify_change;
use manta_app::grid::thousands;
use manta_app::keyvalue::dialogs::DialogId;
use manta_app::keyvalue::{PatternDelete, can_flush, flush_unknown};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, danger_button, env_dot, ghost_button, primary_button,
};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::{ConnectionConfig, EnvTag, WorktreeKey};
use manta_core::driver::{DriverProvider as _, Value};
use manta_core::keyvalue::MAYBE_SAVED;

use super::Shell;
use crate::views::keyvalue_delete::fact_row;
use crate::views::keyvalue_writer::Writer;

/// What it names is as it was when the dialog opened.
pub(super) struct FlushConfirm {
    pub(super) key: WorktreeKey,
    connection: ConnectionConfig,
    keys: KeyCount,
    /// The confirmation, if one is needed.
    typed: Entity<InputState>,
    pub(super) running: bool,
    /// How the only try ended, if it did not work.
    error: Option<String>,
    focus: FocusHandle,
    /// Of Cancel or Close.
    cancel_focus: FocusHandle,
    restore_focus: Option<FocusHandle>,
    _typed_events: Subscription,
}

#[derive(Clone, Copy)]
enum KeyCount {
    Counting,
    Known(u64),
    Unknown,
}

impl FlushConfirm {
    pub(super) fn focus_first(&self, window: &mut Window, cx: &mut App) {
        if self.needs_typing() {
            self.typed.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.cancel_focus.focus(window, cx);
        }
    }

    fn needs_typing(&self) -> bool {
        self.connection.env_tag == EnvTag::Prod && self.error.is_none()
    }

    fn can_confirm(&self, cx: &App) -> bool {
        let typed = self.typed.read(cx).value();
        !self.running
            && self.error.is_none()
            && !matches!(self.keys, KeyCount::Counting)
            && can_flush(&self.key.database, self.connection.env_tag, &typed)
    }
}

impl Shell {
    pub(super) fn open_flush(
        &mut self,
        key: WorktreeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) || self.is_read_only(&key) {
            return;
        }
        let Some(connection) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        let history = self.run_history.clone();
        let writer = Writer::new(&self.services, history, key.database.clone());
        let typed = cx.new(|cx| InputState::new(window, cx));
        let typed_events =
            cx.subscribe_in(&typed, window, |shell, _, event, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => shell.confirm_flush(window, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            });
        let confirm = FlushConfirm {
            key: key.clone(),
            connection: writer.with_current_tag(connection),
            keys: KeyCount::Counting,
            typed,
            running: false,
            error: None,
            focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            restore_focus: window.focused(cx),
            _typed_events: typed_events,
        };
        let Some(id) = self.flush.open(confirm) else {
            return;
        };
        self.plus_menu.open = false;
        self.dismiss_explorer_popovers();
        if let Some(confirm) = self.flush.current() {
            confirm.focus_first(window, cx);
        }
        self.count_keys(id, key, cx);
        cx.notify();
    }

    fn count_keys(&self, id: DialogId, key: WorktreeKey, cx: &mut Context<Self>) {
        let manager = self.services.manager.clone();
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&key.connection_id).await?;
            driver.execute_read(&key.database, "DBSIZE", None).await
        });
        cx.spawn(async move |this, cx| {
            let keys = match job.await {
                Ok(Ok(size)) => match size.rows.first().and_then(|row| row.first()) {
                    Some(Value::Int(keys)) => KeyCount::Known(keys.unsigned_abs()),
                    _ => KeyCount::Unknown,
                },
                _ => KeyCount::Unknown,
            };
            this.update(cx, |shell, cx| {
                if let Some(confirm) = shell.flush.get_mut(id) {
                    confirm.keys = keys;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Closes the dialog, unless a flush is on its way.
    pub(super) fn close_flush(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flush.current().is_some_and(|confirm| confirm.running) {
            return;
        }
        let Some(confirm) = self.flush.id().and_then(|id| self.flush.close(id)) else {
            return;
        };
        confirm
            .restore_focus
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    /// Sends the flush, once: a try that failed leaves only Close.
    fn confirm_flush(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.flush.id();
        let (Some(id), Some(confirm)) = (id, self.flush.current_mut()) else {
            return;
        };
        if !confirm.can_confirm(cx) {
            return;
        }
        confirm.running = true;
        let (key, connection) = (confirm.key.clone(), confirm.connection.clone());
        let keys = match confirm.keys {
            KeyCount::Known(keys) => Some(keys),
            KeyCount::Counting | KeyCount::Unknown => None,
        };
        let history = self.run_history.clone();
        let writer = Writer::new(&self.services, history, key.database.clone());
        let answer = writer.flush(connection.clone(), keys, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = answer.await else {
                return;
            };
            this.update_in(cx, |shell, window, cx| {
                shell.finish_flush(id, keys, result.clone(), window, cx);
                let sent = result.map_or_else(|error| error.contains(MAYBE_SAVED), |()| true);
                if sent {
                    shell.show_all_changed(&key, &connection, cx);
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish_flush(
        &mut self,
        id: DialogId,
        keys: Option<u64>,
        result: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(confirm) = self.flush.get_mut(id) else {
            return;
        };
        confirm.running = false;
        match result {
            Ok(()) => self.close_flush(window, cx),
            Err(error) => {
                confirm.error = Some(if error.contains(MAYBE_SAVED) {
                    format!("{} {error}", flush_unknown(keys))
                } else {
                    error
                });
                confirm.focus_first(window, cx);
            }
        }
        cx.notify();
    }

    /// Like [`Self::show_deleted`], when every key of the database can be another one now.
    pub(super) fn show_all_changed(
        &mut self,
        key: &WorktreeKey,
        connection: &ConnectionConfig,
        cx: &mut Context<Self>,
    ) {
        let all = PatternDelete {
            pattern: "*".into(),
            database: key.database.clone(),
            env: connection.env_tag,
        };
        self.show_deleted(key, connection, &all, cx);
    }

    /// Reads the key tabs and the sidebar of the database again after `delete` on `connection`.
    pub(super) fn show_deleted(
        &mut self,
        key: &WorktreeKey,
        connection: &ConnectionConfig,
        delete: &PatternDelete,
        cx: &mut Context<Self>,
    ) {
        // Another server now: its keys are still there.
        if !self
            .connection(&key.connection_id)
            .is_some_and(|now| !classify_change(connection, now, false).details)
        {
            return;
        }
        for ((tab_key, _), (view, _)) in &self.keyvalues {
            if tab_key == key {
                view.update(cx, |view, cx| view.keys_deleted(delete, cx));
            }
        }
        self.load_key_counts(&key.connection_id, cx);
        self.load_objects(key.clone(), cx);
    }

    pub(super) fn render_flush(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let confirm = self.flush.current()?;
        let p = palette(cx);
        let ended = confirm.error.is_some();
        let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, confirm.running, false);
        let cancel = if ended {
            primary_button("flush-close", tr("Close"), None)
        } else {
            ghost_button("flush-cancel", tr("Cancel"), None)
        };
        let buttons = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                cancel
                    .size(ButtonSize::Dialog)
                    .track_focus(&confirm.cancel_focus)
                    .disabled(confirm.running)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.close_flush(window, cx);
                    })),
            )
            .when(!ended, |d| {
                d.child(
                    danger_button("flush-confirm", tr("Flush"), None)
                        .size(ButtonSize::Dialog)
                        .loading(confirm.running)
                        .disabled(!confirm.running && !confirm.can_confirm(cx))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.confirm_flush(window, cx);
                        })),
                )
            });
        let keys = match confirm.keys {
            KeyCount::Counting => tr("Counting…").into(),
            KeyCount::Known(keys) => thousands(keys),
            KeyCount::Unknown => tr("Unknown").into(),
        };
        let body = div()
            .id("flush-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(ui_rem(18.))
            .flex()
            .flex_col()
            .gap(ui_rem(12.))
            .type_role(TypeRole::Body)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(fact_row(tr("Connection"), confirm.connection.name.clone(), &p))
                    .child(fact_row(tr("Database"), confirm.key.database.clone(), &p))
                    .child(fact_row(tr("Keys"), keys, &p)),
            )
            .when(!ended, |d| {
                d.child(tr("Deletes all keys of this database. This cannot be undone."))
            })
            .when(confirm.needs_typing(), |d| {
                let label = trf!("Type {database} to confirm", database = confirm.key.database);
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_color(rgb(p.muted)).child(label.clone()))
                        .child(
                            div().font_family(mono_font(cx)).child(
                                Input::new(&confirm.typed)
                                    .manta_input(InputSize::Regular)
                                    .aria_label(label)
                                    .disabled(confirm.running),
                            ),
                        ),
                )
            })
            .children(
                confirm
                    .error
                    .clone()
                    .map(|error| div().text_color(rgb(p.danger)).child(error)),
            );
        let shell = cx.entity().downgrade();
        Some(
            modal_shell(
                "flush-dialog",
                size,
                window.viewport_size(),
                policy,
                allow_esc,
                move |window, cx| {
                    shell
                        .update(cx, |this, cx| this.close_flush(window, cx))
                        .ok();
                },
                match ended {
                    true => trf!("Flush {database}", database = confirm.key.database),
                    false => trf!("Flush {database}?", database = confirm.key.database),
                },
                Some(env_dot(confirm.connection.env_tag, cx).into_any_element()),
                body,
                None,
                buttons,
                cx,
            )
            .track_focus(&confirm.focus)
            .focus_trap("flush-dialog-trap", &confirm.focus),
        )
    }
}
