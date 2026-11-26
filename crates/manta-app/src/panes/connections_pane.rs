//! Left pane: saved connections with their environment badge.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_core::connection::ConnectionConfig;

use super::Shell;
use crate::theme::{
    BORDER, ERROR, ROW_HOVER, ROW_SELECTED, SIDEBAR, empty_state, env_badge, pane_header,
};

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> impl IntoElement {
    let body = match &shell.connections {
        Err(err) => empty_state(format!("Could not read connections: {err}"))
            .text_color(rgb(ERROR))
            .into_any_element(),
        Ok(list) if list.is_empty() => empty_state("No saved connections").into_any_element(),
        Ok(list) => div()
            .id("connection-list")
            .flex_1()
            .overflow_y_scroll()
            .children(list.iter().map(|conn| {
                let selected = shell.state.selected_connection() == Some(conn.id.as_str());
                row(conn, selected, cx)
            }))
            .into_any_element(),
    };
    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(SIDEBAR))
        .border_r_1()
        .border_color(rgb(BORDER))
        .child(pane_header("CONNECTIONS"))
        .child(body)
}

fn row(conn: &ConnectionConfig, selected: bool, cx: &Context<Shell>) -> Stateful<Div> {
    let id = conn.id.clone();
    let (label, color) = env_badge(conn.env_tag);
    div()
        .id(SharedString::from(format!("connection-{}", conn.id)))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_1p5()
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(ROW_SELECTED)))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(ROW_HOVER))))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.state.select_connection(id.clone());
            cx.notify();
        }))
        .child(div().text_sm().truncate().child(conn.name.clone()))
        .child(
            div()
                .flex_none()
                .px_1p5()
                .rounded_sm()
                .border_1()
                .border_color(rgb(color))
                .text_xs()
                .text_color(rgb(color))
                .child(label),
        )
}
