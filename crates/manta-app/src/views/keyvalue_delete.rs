//! The dialog that deletes every key that matches a pattern. How the delete runs and what it says
//! is in `manta_app::keyvalue`.

use manta_app::i18n::tr;
use manta_app::trf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::keyvalue::dialogs::{DialogId, Leave};
use manta_app::keyvalue::{
    DeleteJob, DeleteResult, PatternDelete, folder_pattern, matches_all, progress_text,
};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::chrome::{
    CornerExt as _, ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem,
};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, danger_button, env_dot, ghost_button, outline_button,
    primary_button,
};
use manta_app::ui::menu::{Menu, MenuItem};
use manta_app::ui::shortcuts::{CommitStaged, UndoStaged};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::connection::ConnectionConfig;
use manta_core::keyvalue::KvBytes;

use crate::views::HoistedModalChanged;
use crate::views::keyvalue_dialogs::TabDialog;
use crate::views::keyvalue_view::{KeyValueView, KeyValueViewEvent};

const PROGRESS_TICK: Duration = Duration::from_millis(100);

/// Everything in it is as it was when the dialog opened.
pub(super) struct PatternDialog {
    delete: PatternDelete,
    connection: ConnectionConfig,
    /// The name of the type filter, which does not limit the delete.
    type_filter: Option<&'static str>,
    /// The confirmation, if one is needed.
    typed: Entity<InputState>,
    step: Step,
    /// Why the delete did not start.
    error: Option<&'static str>,
    focus: FocusHandle,
    /// Of the button that is there in every step: Cancel, Stop or Close.
    cancel_focus: FocusHandle,
    _typed_events: Subscription,
}

enum Step {
    Ask,
    Running {
        job: Arc<DeleteJob>,
        /// Repaints the number of deleted keys.
        _tick: Task<()>,
    },
    Ended(DeleteResult),
}

impl Drop for PatternDialog {
    /// The delete stops with its dialog, also when the tab closes.
    fn drop(&mut self) {
        self.stop();
    }
}

impl PatternDialog {
    pub(super) fn focus_first(&self, window: &mut Window, cx: &mut App) {
        if matches!(self.step, Step::Ask) && self.delete.confirm_text().is_some() {
            self.typed.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.cancel_focus.focus(window, cx);
        }
    }

    fn stop(&self) {
        if let Step::Running { job, .. } = &self.step {
            job.stop.store(true, Ordering::SeqCst);
        }
    }
}

/// The menu of a folder in the tree.
pub(super) fn folder_menu(
    view: WeakEntity<KeyValueView>,
    path: String,
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
    move |menu, _, cx| {
        // The separator that made the folders of this tab.
        let Ok((pattern, block)) = view.read_with(cx, |view, cx| {
            let pattern = folder_pattern(&path, view.scan.list.separator());
            let block = view.delete_block(&pattern, cx);
            (pattern, block)
        }) else {
            return menu;
        };
        let menu = match block {
            Some(why) => menu.label(why).separator(),
            None => menu,
        };
        let view = view.clone();
        menu.item(
            MenuItem::new(tr("Delete keys in folder…"))
                .icon(IconName::Trash)
                .disabled(block.is_some())
                .on_click(move |_, window, cx| {
                    view.update(cx, |view, cx| {
                        view.start_delete_matching(pattern.clone(), window, cx);
                    })
                    .ok();
                }),
        )
    }
}

impl KeyValueView {
    /// Why the keys that match `pattern` cannot be deleted.
    pub(super) fn delete_block(&self, pattern: &str, cx: &App) -> Option<&'static str> {
        if matches_all(pattern) {
            Some(tr("Search for keys first. To delete all keys, flush the database in the sidebar."))
        } else {
            self.editor.read(cx).write_block()
        }
    }

    fn pattern_delete(&self, pattern: String, connection: &ConnectionConfig) -> PatternDelete {
        PatternDelete {
            pattern,
            database: self.key.database.clone(),
            env: connection.env_tag,
        }
    }

    /// Opens the dialog for `pattern`. If the selected key matches, its edits are dropped first.
    pub(super) fn start_delete_matching(
        &mut self,
        pattern: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_dialog() || self.delete_block(&pattern, cx).is_some() {
            return;
        }
        let delete = self.pattern_delete(pattern.clone(), &self.connection);
        if self
            .selected
            .as_ref()
            .is_some_and(|key| delete.matches(key))
        {
            self.leave(Leave::DeleteMatching(pattern), window, cx);
        } else {
            self.open_delete_matching(pattern, window, cx);
        }
    }

    pub(super) fn open_delete_matching(
        &mut self,
        pattern: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let typed = cx.new(|cx| InputState::new(window, cx));
        let typed_events =
            cx.subscribe_in(&typed, window, |this, _, event, window, cx| match event {
                InputEvent::Change => cx.emit(HoistedModalChanged),
                InputEvent::PressEnter { .. } => this.delete_matching(window, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            });
        let writer = &self.editor.read(cx).writer;
        let connection = writer.with_current_tag(self.connection.clone());
        let dialog = PatternDialog {
            delete: self.pattern_delete(pattern, &connection),
            connection,
            type_filter: self.type_filter_label(),
            typed,
            step: Step::Ask,
            error: None,
            focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            _typed_events: typed_events,
        };
        if self
            .dialogs
            .open(TabDialog::DeleteMatching(Box::new(dialog)))
            .is_none()
        {
            return;
        }
        if let Some(dialog) = self.dialogs.current() {
            dialog.focus_first(window, cx);
        }
        cx.emit(HoistedModalChanged);
    }

    /// Starts the delete of the open dialog, once.
    fn delete_matching(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let (block, writer) = (editor.write_block(), editor.writer.clone());
        let id = self.dialogs.id();
        let (Some(id), Some(TabDialog::DeleteMatching(dialog))) = (id, self.dialogs.current_mut())
        else {
            return;
        };
        let confirmed = dialog.delete.can_confirm(&dialog.typed.read(cx).value());
        if !matches!(dialog.step, Step::Ask) || !confirmed {
            return;
        }
        cx.emit(HoistedModalChanged);
        dialog.error = block;
        if block.is_some() {
            return;
        }
        let (delete, connection) = (dialog.delete.clone(), dialog.connection.clone());
        let job = Arc::new(DeleteJob::default());
        let pattern = delete.pattern.clone();
        let answer = writer.delete_matching(connection.clone(), pattern, job.clone(), cx);
        dialog.step = Step::Running {
            job,
            _tick: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(PROGRESS_TICK).await;
                    let repaint = this.update(cx, |_, cx| cx.emit(HoistedModalChanged));
                    if repaint.is_err() {
                        break;
                    }
                }
            }),
        };
        dialog.focus_first(window, cx);
        cx.spawn(async move |this, cx| {
            let Ok(result) = answer.await else {
                return;
            };
            this.update(cx, |this, cx| {
                this.finish_delete_matching(id, delete, connection, result, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_delete_matching(
        &mut self,
        id: DialogId,
        delete: PatternDelete,
        connection: ConnectionConfig,
        result: DeleteResult,
        cx: &mut Context<Self>,
    ) {
        if let Some(TabDialog::DeleteMatching(dialog)) = self.dialogs.get_mut(id) {
            dialog.step = Step::Ended(result);
        }
        cx.emit(HoistedModalChanged);
        cx.emit(KeyValueViewEvent::KeysDeleted(Box::new(connection), delete));
    }

    /// Reads again what a delete of many keys changed. Edits of the open key stay.
    pub fn keys_deleted(&mut self, delete: &PatternDelete, cx: &mut Context<Self>) {
        self.start_scan(cx);
        self.reload_if(|key| delete.matches(key), cx);
    }

    /// Another tab changed `keys`. `list`: also a name or a TTL, not only a value.
    pub fn keys_changed(&mut self, keys: &[KvBytes], list: bool, cx: &mut Context<Self>) {
        if list && self.scan.searches(keys) {
            self.start_scan(cx);
        }
        self.reload_if(|key| keys.contains(key), cx);
    }

    /// Reads the value of the open key again if `changed`, unless it has edits.
    fn reload_if(&mut self, changed: impl Fn(&KvBytes) -> bool, cx: &mut Context<Self>) {
        if self.selected.as_ref().is_some_and(changed) && !self.has_edits(cx) {
            self.editor.update(cx, |editor, cx| editor.reload(cx));
        }
    }

    /// Closes the dialog. A delete that runs stops after the current batch.
    fn close_delete_matching(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialogs.id() {
            self.dialogs.close(id);
        }
        self.list_focus.focus(window, cx);
        cx.emit(HoistedModalChanged);
    }

    fn stop_delete_matching(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabDialog::DeleteMatching(dialog)) = self.dialogs.current() {
            dialog.stop();
        }
        cx.emit(HoistedModalChanged);
    }

    pub(super) fn render_delete_matching(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let Some(TabDialog::DeleteMatching(dialog)) = self.dialogs.current() else {
            return None;
        };
        let p = palette(cx);
        let press = |act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let view = entity.downgrade();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| act(this, window, cx)).ok();
            }
        };
        let buttons = div().flex().items_center().gap_2();
        let buttons = match &dialog.step {
            Step::Ask => {
                let typed = dialog.typed.read(cx).value();
                buttons
                    .child(
                        ghost_button("kv-delete-cancel", tr("Cancel"), None)
                            .size(ButtonSize::Dialog)
                            .track_focus(&dialog.cancel_focus)
                            .on_click(press(Self::close_delete_matching)),
                    )
                    .child(
                        danger_button("kv-delete-matching", tr("Delete"), None)
                            .size(ButtonSize::Dialog)
                            .disabled(!dialog.delete.can_confirm(&typed))
                            .on_click(press(Self::delete_matching)),
                    )
            }
            Step::Running { job, .. } => buttons.child(
                outline_button("kv-delete-stop", tr("Stop"), None)
                    .size(ButtonSize::Dialog)
                    .track_focus(&dialog.cancel_focus)
                    .loading(job.stop.load(Ordering::SeqCst))
                    .on_click(press(Self::stop_delete_matching)),
            ),
            Step::Ended(_) => buttons.child(
                primary_button("kv-delete-close", tr("Close"), None)
                    .size(ButtonSize::Dialog)
                    .track_focus(&dialog.cancel_focus)
                    .on_click(press(Self::close_delete_matching)),
            ),
        };
        let title = match dialog.step {
            Step::Ask => tr("Delete matching keys?"),
            Step::Running { .. } => tr("Deleting matching keys"),
            Step::Ended(_) => tr("Delete matching keys"),
        };
        let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, false, false);
        let close = entity.downgrade();
        Some(
            modal_shell(
                "kv-delete-dialog",
                size,
                window.viewport_size(),
                policy,
                allow_esc,
                move |window, cx| {
                    close
                        .update(cx, |this, cx| this.close_delete_matching(window, cx))
                        .ok();
                },
                title,
                Some(env_dot(dialog.connection.env_tag, cx).into_any_element()),
                dialog.render_body(&p, cx),
                None,
                buttons,
                cx,
            )
            .on_action(|_: &CommitStaged, _, _| {})
            .on_action(|_: &UndoStaged, _, _| {})
            .track_focus(&dialog.focus)
            .focus_trap("kv-delete-dialog-trap", &dialog.focus)
            .into_any_element(),
        )
    }
}

/// A fact that a dialog names before it deletes many keys.
pub(crate) fn fact_row(label: &'static str, value: impl IntoElement, p: &Palette) -> Div {
    div()
        .flex()
        .items_baseline()
        .gap_2()
        .child(
            div()
                .flex_none()
                .w(ui_rem(84.))
                .text_color(rgb(p.muted))
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(value))
}

impl PatternDialog {
    fn render_body(&self, p: &Palette, cx: &App) -> Stateful<Div> {
        let line = |color: u32, text: String| div().text_color(rgb(color)).child(text);
        // The edge shows a space at the end.
        let pattern = div().flex().child(
            div()
                .min_w_0()
                .px_1p5()
                .corner_sm()
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.bg))
                .font_family(mono_font(cx))
                .text_size(px(mono_font_size(cx)))
                .child(KvBytes(self.delete.pattern.clone().into_bytes()).display()),
        );
        let state = match &self.step {
            Step::Ask => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(line(
                    p.text,
                    tr("Deletes keys of every type that match, also those that are not loaded. \
                     This cannot be undone.")
                        .into(),
                ))
                .children(self.type_filter.map(|label| {
                    line(
                        p.warning,
                        trf!("The type filter {filter} does not limit the delete.", filter = label),
                    )
                }))
                .when(self.delete.confirm_text().is_some(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(line(p.muted, tr("Type the pattern to confirm").into()))
                            .child(
                                div().font_family(mono_font(cx)).child(
                                    Input::new(&self.typed)
                                        .manta_input(InputSize::Regular)
                                        .aria_label(tr("Type the pattern to confirm")),
                                ),
                            ),
                    )
                })
                .children(self.error.map(|error| line(p.danger, error.into()))),
            Step::Running { job, .. } => {
                line(p.text, progress_text(job.deleted.load(Ordering::SeqCst)))
            }
            Step::Ended(result) => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(line(p.text, result.text()))
                .children(result.error().map(|error| line(p.danger, error.into()))),
        };
        div()
            .id("kv-delete-body")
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
                    .child(fact_row(tr("Pattern"), pattern, p))
                    .child(fact_row(tr("Connection"), self.connection.name.clone(), p))
                    .child(fact_row(tr("Database"), self.delete.database.clone(), p)),
            )
            .child(state)
    }
}
