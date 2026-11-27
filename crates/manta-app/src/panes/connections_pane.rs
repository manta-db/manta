//! Left pane: saved connections, each with its engine badge, environment and pending
//! approvals; the header's `+` opens the new-connection form.

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::Loadable;
use manta_core::connection::ConnectionConfig;

use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{
    empty_view, engine_badge, env_dot, error_state, icon_button, primary_button, section_label,
};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::Palette;

use super::Shell;

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let body = match &shell.connections {
        Loadable::Loading => empty_state(p, "Loading connections…").into_any_element(),
        Loadable::Failed(err) => error_state(
            format!("Could not read connections: {err}"),
            "retry-connections",
            cx.listener(|this, _: &ClickEvent, _, cx| this.reload_connections(cx)),
            cx,
        )
        .into_any_element(),
        Loadable::Ready(list) if list.is_empty() => {
            empty_view(IconName::Database, "No connections yet", cx)
                .child(
                    primary_button(
                        "empty-new-connection",
                        "New connection",
                        Some(IconName::Plus),
                    )
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.open_form(window, cx)),
                    ),
                )
                .into_any_element()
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
        .child(
            div()
                .flex()
                .items_center()
                .pl(px(14.))
                .pr_2()
                .pt_1p5()
                .pb_1()
                .child(section_label("Connections", None, cx))
                .child(div().flex_1())
                .child(
                    icon_button("new-connection", IconName::Plus, "New connection")
                        .xsmall()
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_form(window, cx)
                        })),
                ),
        )
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
}

fn row(
    p: &Palette,
    conn: &ConnectionConfig,
    selected: bool,
    pending_approvals: usize,
    cx: &Context<Shell>,
) -> Stateful<Div> {
    let id = conn.id.clone();
    div()
        .id(SharedString::from(format!("connection-{}", conn.id)))
        .flex()
        .items_center()
        .gap_2()
        .mx(px(6.))
        .my(px(1.))
        .px_2()
        .py_1p5()
        .rounded(px(7.))
        .text_size(px(12.))
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            // Like a file tree, a row takes keyboard focus so the app shortcuts apply.
            this.focus.focus(window, cx);
            this.select_connection(id.clone(), cx);
        }))
        .child(engine_badge(conn.engine, px(18.), cx))
        .child(div().flex_1().min_w_0().truncate().child(conn.name.clone()))
        .child(env_dot(conn.env_tag, cx).flex_none())
        .when(pending_approvals > 0, |d| {
            d.child(super::worktree_pane::approval_badge(p, pending_approvals))
        })
}
