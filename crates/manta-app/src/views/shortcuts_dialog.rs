//! Keyboard Shortcuts reference modal dialog with live search filtering.

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::Icon;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{ModalKind, modal_shell, modal_spec};
use manta_app::ui::components::{ghost_button, icon_button, kbd, section_label};
use manta_app::ui::shortcuts::{filter_shortcut_entries, shortcut_reference_entries};
use manta_app::ui::theme_runtime::palette;

const BODY_HEIGHT: f32 = 440.;

pub enum ShortcutsDialogEvent {
    Closed,
}

impl EventEmitter<ShortcutsDialogEvent> for ShortcutsDialog {}

pub struct ShortcutsDialog {
    search: Entity<InputState>,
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
        Self {
            search,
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
}

impl Render for ShortcutsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Shortcuts, false, false);
        let query = self.search.read(cx).value().to_string();
        let total = shortcut_reference_entries().len();
        let entries = filter_shortcut_entries(&query);
        let shown = entries.len();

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
                list = list.child(
                    div()
                        .id(("shortcut-row", idx))
                        .h(px(30.))
                        .px_2()
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .hover(|s| s.bg(rgb(p.hover)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .text_color(rgb(p.text))
                                .child(entry.action),
                        )
                        .child(kbd(entry.keys, cx).flex_none()),
                );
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

        let footer_text = if query.trim().is_empty() {
            format!("{total} shortcuts")
        } else {
            format!("{shown} of {total} shortcuts")
        };
        let footer_left = div()
            .text_size(px(11.))
            .text_color(rgb(p.muted))
            .child(footer_text)
            .into_any_element();

        let footer_right = ghost_button("shortcuts-done", "Done", None)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)));

        let weak = cx.entity().downgrade();
        modal_shell(
            "shortcuts-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                if allow_esc {
                    weak.update(cx, |this, cx| this.close(cx)).ok();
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
    }
}
