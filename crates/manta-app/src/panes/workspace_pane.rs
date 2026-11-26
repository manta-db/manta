//! Center pane: the active worktree's workspace. Tabs and splits are rendered by later tasks;
//! for now it shows which worktree is active.

use gpui_kit::*;

use super::Shell;
use crate::theme::{CANVAS, TEXT_MUTED, empty_state};

pub fn render(shell: &Shell, _cx: &mut Context<Shell>) -> impl IntoElement {
    let pane = div().size_full().flex().flex_col().bg(rgb(CANVAS));
    let (Some(key), Some(worktree)) = (
        shell.state.active_worktree_key(),
        shell.state.active_worktree(),
    ) else {
        return pane.child(empty_state("Select a database to open its workspace"));
    };
    let connection = shell
        .connection(&key.connection_id)
        .map_or(key.connection_id.as_str(), |c| c.name.as_str());
    let tabs = match worktree.tabs.len() {
        0 => "No open tabs".to_string(),
        1 => "1 open tab".to_string(),
        n => format!("{n} open tabs"),
    };
    pane.items_center().justify_center().child(
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .child(
                div()
                    .text_lg()
                    .child(format!("{connection} / {}", key.database)),
            )
            .child(div().text_sm().text_color(rgb(TEXT_MUTED)).child(tabs)),
    )
}
