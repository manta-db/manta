//! The 28px status bar under the main column: location, access policy, agent and approval
//! counts on the left; usage meters and the command-palette hint on the right.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::{RightDockTab, waiting_count};
use manta_app::ui::chrome::{TypeStyleExt, ui_rem};
use manta_app::ui::components::{access_pill, env_dot, kbd};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::{STATUS_BAR_HEIGHT, TypeRole, canvas_color};
use manta_app::ui::window_chrome::CornerRadii;

use super::usage_bar::render_status_meters;
use crate::panes::Shell;

pub fn render(shell: &Shell, corners: CornerRadii, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let conn = shell.state.selected_connection().and_then(|id| shell.connection(id));
    let database = conn.and_then(|c| {
        shell
            .state
            .active_worktree_key()
            .filter(|k| k.connection_id == c.id)
            .map(|k| k.database.clone())
    });
    let location = match (conn, database) {
        (Some(c), Some(db)) => format!("{} · {db}", c.name),
        (Some(c), None) => c.name.clone(),
        (None, _) => "No connection".to_string(),
    };
    let agents = shell.agents.values().filter(|a| a.exit.is_none()).count();
    let pending = waiting_count(shell.state.ordered_cards());

    div()
        .h(ui_rem(STATUS_BAR_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .gap_3()
        .px_3()
        .bg(rgb(canvas_color(&p)))
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.muted))
        .rounded_bl(px(corners.bottom_left))
        .rounded_br(px(corners.bottom_right))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .children(conn.map(|c| env_dot(c.env_tag, cx)))
                .child(location),
        )
        .children(conn.map(|c| access_pill(c.access_mode, cx)))
        .child(format!("{agents} agents"))
        .when(pending > 0, |d| {
            d.child(
                div()
                    .id("status-approvals")
                    .text_color(rgb(p.danger))
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.open_right_dock_tab(RightDockTab::Approvals, cx);
                    }))
                    .child(format!("{pending} needs approval")),
            )
        })
        .child(div().flex_1())
        .when(shell.ui_prefs.ai_usage.show_bottom_bar, |d| {
            d.child(
                div()
                    .id("status-usage")
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.open_right_dock_tab(RightDockTab::Usage, cx);
                    }))
                    .child(render_status_meters(shell, cx)),
            )
        })
        .child(
            div()
                .id("status-palette")
                .flex()
                .items_center()
                .gap_1p5()
                .cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.open_palette(None, window, cx);
                }))
                .child(kbd("Ctrl K", cx))
                .child("commands"),
        )
}
