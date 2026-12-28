//! The Pro gate: the small `Pro` mark on gated entries, the panel that stands in for a gated
//! feature, and the modal that shows the panel when a gated action is started.

use manta_app::i18n::tr;
use manta_app::trf;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::license::{BUY_URL, LicenseStatus, ProFeature, RENEW_URL, current};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::components::{ghost_button, primary_button};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::TypeRole;

use crate::panes::Shell;
use manta_app::ui::shortcuts::OpenLicenseSettings;

/// A small `Pro` label in the accent colour.
pub fn pro_badge(cx: &App) -> impl IntoElement {
    div()
        .flex_none()
        .type_role(TypeRole::Micro)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(palette(cx).accent))
        .child("Pro")
}

type GateHook<V> = fn(&mut V, &mut Window, &mut Context<V>);

/// Title, blurb and the two ways forward; `after` runs first on either button. `on_enter_key`
/// replaces the `OpenLicenseSettings` dispatch, for hosts (modals) that swallow that action.
fn gate_body<V: 'static>(
    feature: ProFeature,
    after: GateHook<V>,
    on_enter_key: Option<GateHook<V>>,
    cx: &mut Context<V>,
) -> Div {
    let p = palette(cx);
    let status = current(cx);
    let invalid_msg = match &status {
        LicenseStatus::Invalid(msg) => Some(msg.clone()),
        _ => None,
    };
    let (buy_label, buy_url) = if matches!(status, LicenseStatus::Lapsed(_)) {
        (tr("Renew"), RENEW_URL)
    } else {
        (tr("Buy Pro"), BUY_URL)
    };
    div()
        .p(ui_rem(18.))
        .flex()
        .flex_col()
        .gap(ui_rem(12.))
        .child(
            div()
                .type_role(TypeRole::SectionTitle)
                .text_color(rgb(p.text))
                .child(trf!("{feature} is part of Manta Pro", feature = tr(feature.title()))),
        )
        .child(
            div()
                .type_role(TypeRole::Body)
                .text_color(rgb(p.muted))
                .child(tr(feature.blurb())),
        )
        .when_some(invalid_msg, |d, msg| {
            d.child(
                div()
                    .type_role(TypeRole::Body)
                    .text_color(rgb(p.danger))
                    .child(msg),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    primary_button("pro-gate-buy", buy_label, None)
                        .size(ButtonSize::Dialog)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.open_url(buy_url);
                            after(this, window, cx);
                        })),
                )
                .child(
                    ghost_button("pro-gate-enter-key", tr("Enter license key"), None)
                        .size(ButtonSize::Dialog)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            after(this, window, cx);
                            match on_enter_key {
                                Some(hook) => hook(this, window, cx),
                                None => window.dispatch_action(Box::new(OpenLicenseSettings), cx),
                            }
                        })),
                ),
        )
}

/// The panel shown in place of a gated feature's tab.
pub fn pro_gate_panel<V: 'static>(
    feature: ProFeature,
    on_enter_key: Option<GateHook<V>>,
    cx: &mut Context<V>,
) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(div().max_w(ui_rem(460.)).child(gate_body(feature, |_, _, _| {}, on_enter_key, cx)))
}

/// The open gate modal; owned by the shell.
pub struct ProGateModal {
    pub feature: ProFeature,
    /// The dialog panel; it traps Tab and takes Esc.
    pub focus: FocusHandle,
    /// Where keyboard focus goes back to when the modal closes.
    pub restore_focus: Option<FocusHandle>,
}

/// The modal over the whole window; the backdrop takes every press.
pub fn render(state: &ProGateModal, window: &Window, cx: &mut Context<Shell>) -> impl IntoElement {
    let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, false, false);
    let shell = cx.entity().downgrade();
    modal_shell(
        "pro-gate-dialog",
        size,
        window.viewport_size(),
        policy,
        allow_esc,
        move |window, cx| {
            if allow_esc {
                shell.update(cx, |this, cx| this.close_pro_gate(window, cx)).ok();
            }
        },
        tr("Manta Pro"),
        None,
        gate_body(state.feature, Shell::close_pro_gate, None, cx),
        None,
        div(),
        cx,
    )
    .track_focus(&state.focus)
    .focus_trap("pro-gate-dialog-trap", &state.focus)
}

impl Shell {
    pub(crate) fn show_pro_gate(
        &mut self,
        feature: ProFeature,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_modal_open(cx) {
            return;
        }
        self.dismiss_overlays_for_modal(window, cx);
        let focus = cx.focus_handle();
        let restore_focus = window.focused(cx);
        focus.focus(window, cx);
        self.pro_gate = Some(ProGateModal { feature, focus, restore_focus });
        cx.notify();
    }

    pub(crate) fn close_pro_gate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gate) = self.pro_gate.take() else {
            return;
        };
        gate.restore_focus.unwrap_or_else(|| self.focus.clone()).focus(window, cx);
        cx.notify();
    }
}
