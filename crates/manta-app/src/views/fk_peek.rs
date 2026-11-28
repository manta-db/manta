//! Shared body for inline row-detail FK peeks and the Ctrl/Cmd+Enter peek popover.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::fk_nav::PeekState;
use manta_app::ui::tokens::Palette;
use manta_core::driver::Value;

use crate::views::data_grid::MONO_SIZE;

/// Renders the contents of a peek (loading, referenced row fields, empty, or error).
pub fn peek_body(p: &Palette, state: &PeekState, table: &str, mono: SharedString) -> Div {
    let body = div().flex().flex_col().gap_1();
    match state {
        PeekState::Loading => {
            body.child(div().text_xs().text_color(rgb(p.muted)).child("Loading…"))
        }
        PeekState::Missing => body.child(
            div()
                .text_xs()
                .text_color(rgb(p.muted))
                .child(format!("No matching row in {table}")),
        ),
        PeekState::Failed(err) => {
            body.child(div().text_xs().text_color(rgb(p.danger)).child(err.clone()))
        }
        PeekState::Row(columns, values) => {
            body.children(columns.iter().enumerate().map(|(i, col)| {
                let val = values.get(i).unwrap_or(&Value::Null);
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .truncate()
                            .child(col.name.clone()),
                    )
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_size(px(MONO_SIZE))
                            .when(*val == Value::Null, |d| d.italic().text_color(rgb(p.muted)))
                            .child(val.to_string()),
                    )
            }))
        }
    }
}
