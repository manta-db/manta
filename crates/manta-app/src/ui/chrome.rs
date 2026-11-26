//! Small shared pieces of pane chrome, coloured from the active palette.

use gpui_kit::*;
use manta_core::connection::{AccessMode, EnvTag};

use super::tokens::Palette;

/// Lowercase environment label shown next to its colour.
pub fn env_label(tag: EnvTag) -> &'static str {
    match tag {
        EnvTag::Local => "local",
        EnvTag::Staging => "staging",
        EnvTag::Prod => "prod",
    }
}

/// Access-mode label shown in the status strips.
pub fn access_mode_label(mode: AccessMode) -> &'static str {
    match mode {
        AccessMode::ReadOnly => "read-only",
        AccessMode::ApprovalRequired => "approval required",
        AccessMode::AutoApprove => "auto-approve",
    }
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
