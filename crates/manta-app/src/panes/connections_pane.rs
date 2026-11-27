//! Left pane: saved connections, each with its engine badge, environment and pending
//! approvals; the header's `+` opens the new-connection form. A row's `⋯` button (shown on
//! hover) and a right-click open its menu: Edit…, Delete….

use gpui_kit::assets::IconName;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Selectable as _, Sizable as _};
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
use crate::views::plus_menu::menu_item;

const MENU_WIDTH: f32 = 160.;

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
                let menu_open = shell.row_menu.as_deref() == Some(conn.id.as_str());
                row(p, conn, selected, badge, menu_open, cx)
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
        .when_some(shell.delete_error.clone(), |d, err| {
            d.child(
                div()
                    .pl(px(14.))
                    .pr_2()
                    .pb_1()
                    .text_xs()
                    .text_color(rgb(p.danger))
                    .child(err),
            )
        })
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
}

fn row(
    p: &Palette,
    conn: &ConnectionConfig,
    selected: bool,
    pending_approvals: usize,
    menu_open: bool,
    cx: &Context<Shell>,
) -> Stateful<Div> {
    let id = conn.id.clone();
    let menu_id = conn.id.clone();
    let group = SharedString::from(format!("connection-{}", conn.id));
    div()
        .id(group.clone())
        .group(group.clone())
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
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.set_row_menu(menu_id.clone(), true, cx)
            }),
        )
        .child(engine_badge(conn.engine, px(18.), cx))
        .child(div().flex_1().min_w_0().truncate().child(conn.name.clone()))
        .child(env_dot(conn.env_tag, cx).flex_none())
        .when(pending_approvals > 0, |d| {
            d.child(super::worktree_pane::approval_badge(p, pending_approvals))
        })
        .child(
            // Negative margins keep the row as tall as without the button.
            div()
                .flex_none()
                .my(px(-2.))
                .when(!menu_open, |d| {
                    d.opacity(0.).group_hover(group, |s| s.opacity(1.))
                })
                .child(row_menu(conn, menu_open, cx)),
        )
}

/// The row's `⋯` button and its menu (also opened by a right-click on the row).
fn row_menu(conn: &ConnectionConfig, open: bool, cx: &Context<Shell>) -> Popover {
    let weak = cx.entity().downgrade();
    let id = conn.id.clone();
    let (edit_id, delete_id) = (conn.id.clone(), conn.id.clone());
    Popover::new(SharedString::from(format!("conn-menu-{}", conn.id)))
        .anchor(Anchor::TopLeft)
        .open(open)
        .on_open_change(move |open, _, cx| {
            weak.update(cx, |shell, cx| shell.set_row_menu(id.clone(), *open, cx))
                .ok();
        })
        .trigger(
            icon_button(
                SharedString::from(format!("conn-actions-{}", conn.id)),
                IconName::Ellipsis,
                "Connection actions",
            )
            .xsmall()
            .selected(open),
        )
        .p_1p5()
        .child(
            div()
                .w(px(MENU_WIDTH))
                .flex()
                .flex_col()
                .child(
                    menu_item(
                        SharedString::from(format!("conn-edit-{}", conn.id)),
                        IconName::Pencil,
                        "Edit…",
                        cx,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.set_row_menu(edit_id.clone(), false, cx);
                            this.open_edit_form(edit_id.clone(), window, cx);
                        },
                    )),
                )
                .child(
                    menu_item(
                        SharedString::from(format!("conn-delete-{}", conn.id)),
                        IconName::Trash,
                        "Delete…",
                        cx,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.set_row_menu(delete_id.clone(), false, cx);
                            this.request_delete(delete_id.clone(), window, cx);
                        },
                    )),
                ),
        )
}
