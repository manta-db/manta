//! Left pane: saved connections with their environment badge.

use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::Loadable;
use manta_core::connection::ConnectionConfig;

use manta_app::ui::chrome::{empty_state, env_label, pane_header};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::{Palette, env_color};

use super::Shell;

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> impl IntoElement {
    let p = palette(cx);
    let body = match &shell.connections {
        Loadable::Loading => empty_state(p, "Loading connections…").into_any_element(),
        Loadable::Failed(err) => empty_state(p, format!("Could not read connections: {err}"))
            .text_color(rgb(p.danger))
            .into_any_element(),
        Loadable::Ready(list) if list.is_empty() => {
            empty_state(p, "No saved connections").into_any_element()
        }
        Loadable::Ready(list) => div()
            .id("connection-list")
            .flex_1()
            .overflow_y_scroll()
            .children(list.iter().map(|conn| {
                let selected = shell.state.selected_connection() == Some(conn.id.as_str());
                let badge = shell.state.connection_badge_count(&conn.id);
                row(p, conn, selected, badge, cx)
            }))
            .into_any_element(),
    };
    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(p.sidebar))
        .border_r_1()
        .border_color(rgb(p.border))
        .child(pane_header(p, "CONNECTIONS"))
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
        .child(
            div().p_2().border_t_1().border_color(rgb(p.border)).child(
                Button::new("new-connection")
                    .label("+ New Connection")
                    .small()
                    .ghost()
                    .w_full()
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.open_form(window, cx)),
                    ),
            ),
        )
}

fn row(
    p: &Palette,
    conn: &ConnectionConfig,
    selected: bool,
    pending_approvals: usize,
    cx: &Context<Shell>,
) -> Stateful<Div> {
    let id = conn.id.clone();
    let (label, color) = (env_label(conn.env_tag), env_color(conn.env_tag));
    div()
        .id(SharedString::from(format!("connection-{}", conn.id)))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_1p5()
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.select_connection(id.clone(), cx);
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .truncate()
                .child(conn.name.clone()),
        )
        .when(pending_approvals > 0, |d| {
            d.child(super::worktree_pane::approval_badge(p, pending_approvals))
        })
        .child(
            div()
                .flex_none()
                .px_1p5()
                .rounded_sm()
                .border_1()
                .border_color(rgb(color))
                .text_xs()
                // Environment colours are not AA as text on light surfaces: the
                // coloured border carries the hue, the label stays legible.
                .text_color(rgb(p.text))
                .child(label),
        )
}
