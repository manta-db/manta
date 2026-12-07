//! Keyboard Shortcuts modal dialog: live search filtering + click-to-rebind custom shortcuts.

use std::collections::BTreeMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::Icon;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{ModalKind, modal_shell, modal_spec};
use manta_app::ui::components::{ghost_button, icon_button, kbd, section_label};
use manta_app::ui::shortcuts::{
    effective_shortcut_label, filter_shortcut_entries, keystroke_to_binding, rebind_keys,
    shortcut_reference_entries,
};
use manta_app::ui::theme_runtime::{current_ui_prefs, palette, save_ui_prefs, with_alpha};

const BODY_HEIGHT: f32 = 440.;

pub enum ShortcutsDialogEvent {
    Closed,
}

impl EventEmitter<ShortcutsDialogEvent> for ShortcutsDialog {}

pub struct ShortcutsDialog {
    search: Entity<InputState>,
    overrides: BTreeMap<String, String>,
    recording_id: Option<&'static str>,
    focus: FocusHandle,
    _sub: Subscription,
}

impl ShortcutsDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter shortcuts…"));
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
            focus: cx.focus_handle(),
            _sub: sub,
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.focus_handle(cx).focus(window, cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(ShortcutsDialogEvent::Closed);
    }

    fn start_recording(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.recording_id = Some(id);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn save_override(&mut self, id: &'static str, binding: String, cx: &mut Context<Self>) {
        self.overrides.insert(id.to_string(), binding.clone());
        let next = self.overrides.clone();
        save_ui_prefs(cx, move |p| {
            p.shortcut_overrides.insert(id.to_string(), binding);
        });
        rebind_keys(&next, cx);
        self.recording_id = None;
        cx.notify();
    }

    fn reset_one(&mut self, id: &'static str, cx: &mut Context<Self>) {
        self.overrides.remove(id);
        let next = self.overrides.clone();
        save_ui_prefs(cx, move |p| {
            p.shortcut_overrides.remove(id);
        });
        rebind_keys(&next, cx);
        cx.notify();
    }

    fn reset_all(&mut self, cx: &mut Context<Self>) {
        self.overrides.clear();
        let next = self.overrides.clone();
        save_ui_prefs(cx, |p| {
            p.shortcut_overrides.clear();
        });
        rebind_keys(&next, cx);
        self.recording_id = None;
        cx.notify();
    }
}

impl Render for ShortcutsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Shortcuts, false, false);
        let query = self.search.read(cx).value().to_string();
        let total = shortcut_reference_entries().len();
        let entries = filter_shortcut_entries(&query);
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
                        .small()
                        .prefix(Icon::new(IconName::Search).size_3()),
                ),
            )
            .when(!query.trim().is_empty(), |d| {
                d.child(
                    icon_button("shortcuts-clear-filter", IconName::Close, "Clear filter")
                        .xsmall()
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
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child(format!("No shortcuts matching \"{}\"", query.trim())),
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
                            .child(section_label(entry.scope, None, cx)),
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
                    .h(px(30.))
                    .px_2()
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .when(is_recording, |d| d.bg(with_alpha(p.accent, 0.14)))
                    .when(!is_recording, |d| d.hover(|s| s.bg(rgb(p.hover))))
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
                            .text_sm()
                            .text_color(rgb(p.text))
                            .child(entry.action),
                    );

                if is_recording {
                    row_el = row_el.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.accent))
                            .child("Press keys… (Esc to cancel)"),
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
                                        "Reset to default",
                                    )
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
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
            .h(px(BODY_HEIGHT))
            .flex_shrink_1()
            .flex()
            .flex_col()
            .min_h_0()
            .child(search_strip)
            .child(list);

        let custom_count = self.overrides.len();
        let footer_text = if query.trim().is_empty() {
            if custom_count > 0 {
                format!("{total} shortcuts · {custom_count} customized · Click any row to rebind")
            } else {
                format!("{total} shortcuts · Click a row to rebind")
            }
        } else {
            format!("{shown} of {total} shortcuts")
        };
        let footer_left = div()
            .text_size(px(11.))
            .text_color(rgb(p.muted))
            .child(footer_text)
            .into_any_element();

        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .when(custom_count > 0, |d| {
                d.child(
                    ghost_button("shortcuts-reset-all", "Reset defaults", None)
                        .small()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset_all(cx))),
                )
            })
            .child(
                ghost_button("shortcuts-done", "Done", None)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx))),
            );

        let weak = cx.entity().downgrade();
        modal_shell(
            "shortcuts-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc && recording.is_none(),
            move |_, cx| {
                if allow_esc && recording.is_none() {
                    let _ = weak.update(cx, |this, cx| this.close(cx));
                }
            },
            "Keyboard Shortcuts",
            None,
            body,
            Some(footer_left),
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("shortcuts-dialog", &self.focus)
        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
            let Some(rec_id) = this.recording_id else {
                return;
            };
            if ev.keystroke.key.eq_ignore_ascii_case("escape") {
                this.recording_id = None;
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if let Some(binding) = keystroke_to_binding(&ev.keystroke) {
                this.save_override(rec_id, binding, cx);
                window.prevent_default();
                cx.stop_propagation();
            }
        }))
    }
}
