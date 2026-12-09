//! Manta's switch. Ported from gpui-component 0.11.0 (`src/switch.rs`),
//! licensed under Apache-2.0. Behaviour and colours are the library's; the
//! track and knob take herdr's toggle metrics ([`SWITCH_METRICS`]), the label
//! is `Body` text, and only the options Manta uses are kept.

use gpui_kit::base::{
    LayoutDirection, LogicalStyledExt as _, StyledExt as _, Switch as BaseSwitch, SwitchThumb,
    SwitchTrack, spring,
};
use gpui_kit::component::{ActiveTheme as _, ThemeStyled as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::rc::Rc;

use super::chrome::{TypeStyleExt as _, ui_rem};
use super::tokens::TypeRole;

/// Herdr's toggle at 100% UI scale: track width, track height, track radius,
/// knob size.
pub const SWITCH_METRICS: (f32, f32, f32, f32) = (36.0, 20.0, 10.0, 16.0);
/// Gap between the knob and the track edge (a 1px border plus 1px padding).
const INSET: Pixels = px(2.);

type OnClick = Rc<dyn Fn(&bool, &mut Window, &mut App)>;

/// A switch that can be toggled on or off.
#[derive(IntoElement)]
pub struct MantaSwitch {
    id: ElementId,
    checked: bool,
    disabled: bool,
    label: Option<SharedString>,
    /// The announced name, when the visible label is not it.
    accessibility_label: Option<SharedString>,
    on_click: Option<OnClick>,
}

impl MantaSwitch {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            checked: false,
            disabled: false,
            label: None,
            accessibility_label: None,
            on_click: None,
        }
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The name a screen reader announces; defaults to the label. Set it
    /// whenever the switch has no visible label.
    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Handles a requested checked value. The owner writes it and calls
    /// `cx.notify()`; a disabled switch never calls it.
    pub fn on_click(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for MantaSwitch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let checked = self.checked;
        let accessibility_label = self.accessibility_label.or_else(|| self.label.clone());
        let focus_handle = window
            .use_keyed_state(self.id.clone(), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let is_focused = focus_handle.is_focused(window);

        let checked_bg: Background = cx.theme().tokens.primary.into();
        let unchecked_bg: Background = cx.theme().tokens.switch.into();
        // GPUI's element opacity multiplies each primitive's alpha instead of
        // compositing the subtree as one group, so fading the whole control
        // would let the track show through the thumb. Fading the track alone
        // lands on the pixels a grouped fade would: the thumb is `background`.
        let disabled_bg = if checked { checked_bg } else { unchecked_bg }.opacity(0.5);
        let thumb_bg: Background = cx.theme().tokens.switch_thumb.into();
        let disabled_label_color = cx.theme().muted_foreground;

        let (w, h, radius, knob) = SWITCH_METRICS;
        let rem = window.rem_size();
        let track_w = ui_rem(w).to_pixels(rem);
        let knob_px = ui_rem(knob).to_pixels(rem);

        // The spring owns the thumb's position end to end and reverses from
        // wherever the thumb is when the switch is toggled mid-travel.
        let thumb_x = spring(
            (self.id.clone(), "thumb"),
            if checked {
                track_w - knob_px - INSET * 2
            } else {
                px(0.)
            },
            cx.theme().motion_tokens().spring_move,
            window,
            cx,
        );

        let rtl = LayoutDirection::global(cx).is_rtl();
        BaseSwitch::new(self.id.clone())
            .checked(checked)
            .disabled(self.disabled)
            .styles(|styles| {
                styles.disabled(|style| style.text_color(disabled_label_color).cursor_not_allowed())
            })
            .when_some(accessibility_label, |this, label| {
                this.accessibility_label(label)
            })
            .when_some(self.on_click, |this, on_click| {
                this.on_change(move |next, _, window, cx| on_click(&next, window, cx))
            })
            .track_focus(&focus_handle)
            .h_flex()
            .gap_2()
            .items_start()
            // The label sits after the track, which is its left in RTL.
            .when(rtl, |this| this.flex_row_reverse())
            .child(
                SwitchTrack::new((self.id.clone(), "track"))
                    .checked(checked)
                    .disabled(self.disabled)
                    .w(ui_rem(w))
                    .h(ui_rem(h))
                    .flex_shrink_0()
                    .rounded(ui_rem(radius))
                    // The thumb rests on the start edge and travels to the end.
                    .flex_row_dir(cx)
                    .items_center()
                    // A 1px border plus 1px padding, not a 2px border: the
                    // focus ring tints the border solid, which keeps the ring
                    // visible on an unchecked track.
                    .border_1()
                    .border_color(cx.theme().transparent)
                    .p(INSET - px(1.))
                    .when(!checked, |this| this.bg(unchecked_bg))
                    .styles(|styles| {
                        styles
                            .checked(|style| style.bg(checked_bg))
                            .disabled(|style| style.bg(disabled_bg))
                    })
                    // The ring hugs the track, not the row, so the label stays
                    // outside it.
                    .when(is_focused, |this| this.focus_ring_style(window, cx))
                    .child(
                        SwitchThumb::new(checked)
                            .rounded_full()
                            .size(ui_rem(knob))
                            .inset_s(thumb_x, cx)
                            .bg(thumb_bg),
                    ),
            )
            .when_some(self.label, |this, label| {
                this.child(
                    div()
                        .min_w_0()
                        .line_height(ui_rem(h))
                        .text_role(TypeRole::Body)
                        .child(label),
                )
            })
    }
}
