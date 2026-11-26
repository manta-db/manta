//! Dark palette for the shell (the only theme for now).

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;
use manta_core::connection::EnvTag;

pub const CANVAS: u32 = 0x0f0f12;
pub const SIDEBAR: u32 = 0x141417;
pub const BORDER: u32 = 0x27272a;
pub const TEXT: u32 = 0xe4e4e7;
pub const TEXT_MUTED: u32 = 0x71717a;
pub const ROW_HOVER: u32 = 0x1c1c21;
pub const ROW_SELECTED: u32 = 0x27272a;
pub const ERROR: u32 = 0xf87171;
pub const WARNING: u32 = 0xf59e0b;
pub const AGENT_RUNNING: u32 = 0x22c55e;
/// Background of a grid cell holding a staged (uncommitted) edit.
pub const STAGED: u32 = 0x3d2f0c;

pub const ENV_LOCAL: u32 = 0x22c55e;
pub const ENV_STAGING: u32 = 0xf59e0b;
pub const ENV_PROD: u32 = 0xef4444;

/// Switches the component library (resize handles, scrollbars) to its dark theme.
pub fn init(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
}

/// Label and color of the environment badge.
pub fn env_badge(tag: EnvTag) -> (&'static str, u32) {
    match tag {
        EnvTag::Local => ("local", ENV_LOCAL),
        EnvTag::Staging => ("staging", ENV_STAGING),
        EnvTag::Prod => ("prod", ENV_PROD),
    }
}

/// Small uppercase pane header.
pub fn pane_header(title: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(rgb(BORDER))
        .text_xs()
        .text_color(rgb(TEXT_MUTED))
        .child(title.into())
}

/// Muted centered-ish placeholder text for empty panes.
pub fn empty_state(text: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_4()
        .text_sm()
        .text_color(rgb(TEXT_MUTED))
        .child(text.into())
}
