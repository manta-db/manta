//! Shared body for inline row-detail FK peeks and the Ctrl/Cmd+Enter peek popover.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Selectable, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::fk_nav::{FkTarget, PeekState};
use manta_app::ui::chrome::TypeStyleExt;
use manta_app::ui::theme_runtime::mono_font_size;
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::driver::Value;

/// Renders the contents of a peek (loading, referenced row fields, empty, or error).
pub fn peek_body(
    p: &Palette,
    state: &PeekState,
    table: &str,
    mono: SharedString,
    cx: &App,
) -> Div {
    let body = div().flex().flex_col().gap_1();
    match state {
        PeekState::Loading => body.child(
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child("Loading…"),
        ),
        PeekState::Missing => body.child(
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(format!("No matching row in {table}")),
        ),
        PeekState::Failed(err) => body.child(
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.danger))
                .child(err.clone()),
        ),
        PeekState::Row(columns, values) => {
            let mono_px = mono_font_size(cx);
            body.children(columns.iter().enumerate().map(|(i, col)| {
                let val = values.get(i).unwrap_or(&Value::Null);
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .truncate()
                            .child(col.name.clone()),
                    )
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_size(px(mono_px))
                            .when(*val == Value::Null, |d| d.italic().text_color(rgb(p.muted)))
                            .child(val.to_string()),
                    )
            }))
        }
    }
}

/// Popover content card: header `{table} · {display}`, scrollable `peek_body`, footer
/// `Open in new tab` button and `Esc` hint.
pub fn peek_popover_card(
    p: &Palette,
    target: &FkTarget,
    state: &PeekState,
    mono: SharedString,
    cx: &App,
    on_open_tab: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .w(px(300.))
        .max_w(px(360.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .pb_1p5()
                .border_b_1()
                .border_color(rgb(p.border))
                .type_role(TypeRole::SectionTitle)
                .truncate()
                .child(target.tab_title()),
        )
        .child(
            div()
                .id("fk-peek-popover-body")
                .max_h(px(260.))
                .overflow_y_scroll()
                .child(peek_body(p, state, &target.table, mono, cx)),
        )
        .child(
            div()
                .pt_1p5()
                .border_t_1()
                .border_color(rgb(p.border))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    Button::new("fk-peek-open-tab")
                        .label("Open in new tab")
                        .xsmall()
                        .ghost()
                        .on_click(on_open_tab),
                )
                .child(
                    div()
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child("Esc"),
                ),
        )
}

/// Adapts any grid cell element to `Popover::trigger`'s `Selectable` bound without altering layout.
pub struct CellAnchor(pub AnyElement);

impl Selectable for CellAnchor {
    fn selected(self, _selected: bool) -> Self {
        self
    }

    fn is_selected(&self) -> bool {
        false
    }
}

impl IntoElement for CellAnchor {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        self.0
    }
}
