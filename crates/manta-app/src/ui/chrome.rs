//! Small shared pieces of pane chrome, coloured from the active palette.

use gpui_kit::*;
use manta_core::connection::EnvTag;

use super::tokens::Palette;

/// Lowercase environment label shown next to its colour.
pub fn env_label(tag: EnvTag) -> &'static str {
    match tag {
        EnvTag::Local => "local",
        EnvTag::Staging => "staging",
        EnvTag::Prod => "prod",
    }
}

/// Small uppercase pane header.
pub fn pane_header(p: &Palette, title: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(rgb(p.border))
        .text_xs()
        .text_color(rgb(p.muted))
        .child(title.into())
}

/// Muted placeholder text for empty panes.
pub fn empty_state(p: &Palette, text: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_4()
        .text_sm()
        .text_color(rgb(p.muted))
        .child(text.into())
}
