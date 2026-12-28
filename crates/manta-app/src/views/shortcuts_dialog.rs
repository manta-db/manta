//! Keyboard Shortcuts modal dialog: live search filtering + click-to-rebind custom shortcuts.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use std::collections::BTreeMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{ghost_button, icon_button, kbd, section_label};
use manta_app::ui::shortcuts::{
    effective_shortcut_label, filter_shortcut_entries, find_shortcut_conflict,
    keystroke_to_binding, rebind_keys, shortcut_reference_entries,
};
use manta_app::ui::theme_runtime::{current_ui_prefs, palette, save_ui_prefs, with_alpha};
use manta_app::ui::tokens::TypeRole;

const BODY_HEIGHT: f32 = 440.;

pub enum ShortcutsDialogEvent {
    Closed,
}

impl EventEmitter<ShortcutsDialogEvent> for ShortcutsDialog {}

pub struct ShortcutsDialog {
    search: Entity<InputState>,
    overrides: BTreeMap<String, String>,
    recording_id: Option<&'static str>,
    record_sub: Option<Subscription>,
    notice: Option<(bool, String)>,
    focus: FocusHandle,
    _sub: Subscription,
}

impl ShortcutsDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Filter shortcuts…")));
        let sub = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let overrides = current_ui_prefs(cx).shortcut_overrides;
        Self {
            search,
            overrides,
            recording_id: None,
            record_sub: None,
            notice: None,
            focus: cx.focus_handle(),
            _sub: sub,
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.focus_handle(cx).focus(window, cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.stop_recording();
        cx.emit(ShortcutsDialogEvent::Closed);
    }

    fn stop_recording(&mut self) {
        self.recording_id = None;
        self.record_sub = None;
    }

    fn start_recording(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_recording();
        self.recording_id = Some(id);
        self.notice = None;
        let weak = cx.entity().downgrade();
        let sub = cx.intercept_keystrokes(move |ev: &KeystrokeEvent, _window, cx| {
            let ks = ev.keystroke.clone();
            let handled = weak
                .update(cx, |this, cx| {
                    let Some(rec_id) = this.recording_id else {
                        return false;
                    };
                    if ks.key.eq_ignore_ascii_case("escape") {
                        this.stop_recording();
                        this.notice = None;
                        cx.notify();
                        return true;
                    }
                    let key_lower = ks.key.to_ascii_lowercase();
                    if matches!(
                        key_lower.as_str(),
                        "control" | "shift" | "alt" | "platform" | "meta" | "super"
                    ) {
                        return true;
                    }
                    if let Some(binding) = keystroke_to_binding(&ks) {
                        this.save_override(rec_id, binding, cx);
                    } else {
                        this.notice = Some((
                            true,
                            tr("Use Ctrl/Cmd/Alt + key or F1–F12 (Esc to cancel).").into(),
                        ));
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if handled {
                cx.stop_propagation();
            }
        });
        self.record_sub = Some(sub);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn save_override(&mut self, id: &'static str, binding: String, cx: &mut Context<Self>) {
        let conflict = find_shortcut_conflict(id, &binding, &self.overrides);
        self.overrides.insert(id.to_string(), binding.clone());
        let next = self.overrides.clone();
        save_ui_prefs(cx, move |p| {
            p.shortcut_overrides.insert(id.to_string(), binding);
        });
        rebind_keys(&next, cx);
        self.stop_recording();
        self.notice = conflict.map(|c| {
            (
                false,
                trf!("Shadows \"{action}\" ({scope}). New binding takes priority.", action = tr(c.action), scope = tr(c.scope)),
            )
        });
        cx.notify();
    }

    fn reset_one(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.stop_recording();
        self.overrides.remove(id);
        let next = self.overrides.clone();
        save_ui_prefs(cx, move |p| {
            p.shortcut_overrides.remove(id);
        });
        rebind_keys(&next, cx);
        self.notice = None;
        cx.notify();
    }

    fn reset_all(&mut self, cx: &mut Context<Self>) {
        self.stop_recording();
        self.overrides.clear();
        let next = self.overrides.clone();
        save_ui_prefs(cx, |p| {
            p.shortcut_overrides.clear();
        });
        rebind_keys(&next, cx);
        self.notice = None;
        cx.notify();
    }
}

impl Render for ShortcutsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Shortcuts, false, false);
        let query = self.search.read(cx).value().to_string();
        let total = shortcut_reference_entries().len();
        let entries = filter_shortcut_entries(&query, &self.overrides);
        let shown = entries.len();
        let recording = self.recording_id;

        let search_strip = div()
            .px_4()
            .py_2p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
                        .manta_input(InputSize::Regular)
                        .prefix(Icon::new(IconName::Search).size_3()),
                ),
            )
            .when(!query.trim().is_empty(), |d| {
                d.child(
                    icon_button("shortcuts-clear-filter", IconName::Close, tr("Clear filter"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.search.update(cx, |s, cx| s.set_value("", window, cx));
                            this.focus_initial(window, cx);
                            cx.notify();
                        })),
                )
            });

        let mut list = div()
            .id("shortcuts-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_0p5();

        if entries.is_empty() {
            list = list.child(
                div()
                    .py_8()
                    .flex()
                    .items_center()
                    .justify_center()
                    .type_role(TypeRole::Body)
                    .text_color(rgb(p.muted))
                    .child(trf!("No shortcuts matching \"{query}\"", query = query.trim())),
            );
        } else {
            let mut prev_scope: Option<&'static str> = None;
            for (idx, entry) in entries.into_iter().enumerate() {
                if prev_scope != Some(entry.scope) {
                    list = list.child(
                        div()
                            .when(prev_scope.is_some(), |d| d.mt_3())
                            .mb_1()
                            .px_2()
                            .child(section_label(tr(entry.scope), None, cx)),
                    );
                    prev_scope = Some(entry.scope);
                }
                let is_recording = recording == Some(entry.id) && entry.rebindable();
                let is_custom = entry.rebindable() && self.overrides.contains_key(entry.id);
                let label = effective_shortcut_label(&entry, &self.overrides);
                let id_for_click = entry.id;
                let id_for_reset = entry.id;

                let mut row_el = div()
                    .id(("shortcut-row", idx))
                    .h(ui_rem(30.))
                    .px_2()
                    .corner_md()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .when(is_recording, |d| d.bg(with_alpha(p.accent, 0.14)))
                    .when(!is_recording && entry.rebindable(), |d| {
                        d.hover(|s| s.bg(rgb(p.hover)))
                    })
                    .when(entry.rebindable(), |d| {
                        d.cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.start_recording(id_for_click, window, cx);
                            }))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_role(TypeRole::Body)
                            .text_color(rgb(if entry.rebindable() { p.text } else { p.muted }))
                            .child(tr(entry.action)),
                    );

                if is_recording {
                    row_el = row_el.child(
                        div()
                            .flex_none()
                            .type_role(TypeRole::Secondary)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.accent))
                            .child(tr("Press keys… (Esc to cancel)")),
                    );
                } else {
                    row_el = row_el.child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when(is_custom, |d| {
                                d.child(
                                    icon_button(
                                        SharedString::from(format!("reset-sc-{idx}")),
                                        IconName::RotateCcw,
                                        tr("Reset to default"),
                                    )
                                    .size(ButtonSize::IconSm)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.reset_one(id_for_reset, cx);
                                    })),
                                )
                            })
                            .child(kbd(&label, cx).flex_none()),
                    );
                }

                list = list.child(row_el);
            }
        }

        let body = div()
            .h(ui_rem(BODY_HEIGHT))
            .flex_shrink_1()
            .flex()
            .flex_col()
            .min_h_0()
            .child(search_strip)
            .when_some(self.notice.clone(), |d, (is_err, msg)| {
                let color = if is_err { p.danger } else { p.warning };
                d.child(
                    div()
                        .px_4()
                        .py_1p5()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .bg(with_alpha(color, 0.1))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(color))
                        .child(msg),
                )
            })
            .child(list);

        let custom_count = self.overrides.len();
        let footer_text = if query.trim().is_empty() {
            if custom_count > 0 {
                trf!("{total} shortcuts · {custom} customized · Click a rebindable row to record", total = total, custom = custom_count)
            } else {
                trf!("{total} shortcuts · Click a rebindable row to record", total = total)
            }
        } else {
            trf!("{shown} of {total} shortcuts", shown = shown, total = total)
        };
        let footer_left = div()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .child(footer_text)
            .into_any_element();

        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .when(custom_count > 0, |d| {
                d.child(
                    ghost_button("shortcuts-reset-all", tr("Reset defaults"), None)
                        .size(ButtonSize::Dialog)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset_all(cx))),
                )
            })
            .child(
                ghost_button("shortcuts-done", tr("Done"), None)
                    .size(ButtonSize::Dialog)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx))),
            );

        let weak = cx.entity().downgrade();
        modal_shell(
            "shortcuts-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.recording_id.is_some() {
                        this.stop_recording();
                        cx.notify();
                    } else {
                        this.close(cx);
                    }
                });
            },
            tr("Keyboard Shortcuts"),
            None,
            body,
            Some(footer_left),
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("shortcuts-dialog", &self.focus)
    }
}
