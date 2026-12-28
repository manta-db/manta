//! The 28px status bar under the main column: location, access policy, agent and approval
//! counts on the left; usage meters and the command-palette hint on the right.

use manta_app::i18n::tr;
use manta_app::trf;
use gpui_kit::component::popover::Popover;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::HashSet;

use manta_app::agent_status::AgentState;
use manta_app::state::RightDockTab;
use manta_app::ui::chrome::{TypeStyleExt, ui_rem};
use manta_app::ui::components::{access_pill, env_dot, kbd};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::{STATUS_BAR_HEIGHT, TypeRole, canvas_color};
use manta_app::ui::window_chrome::CornerRadii;
use manta_core::approval::ApprovalState;

use super::fk_peek::CellAnchor;
use super::usage_bar::{render_status_meters, render_usage_popover};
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
        (None, _) => tr("No connection").to_string(),
    };
    let agents = shell.agents.values().filter(|a| a.exit.is_none()).count();
    // Manta approvals reach agents through their trackers; approvals of sessions with no agent
    // tab (an external MCP client) count too, so a pending approval is never hidden.
    let outside: HashSet<&str> = shell
        .state
        .ordered_cards()
        .into_iter()
        .filter(|r| {
            r.state == ApprovalState::Pending
                && !shell.agents.contains_key(&r.request.agent_session_id)
        })
        .map(|r| r.request.agent_session_id.as_str())
        .collect();
    let approvals = !outside.is_empty() || shell.agents.values().any(|a| a.approval_pending);
    let needs_you = outside.len()
        + shell
            .agents
            .values()
            .filter(|a| a.tracker.state() == AgentState::NeedsYou)
            .count();

    div()
        .h(ui_rem(STATUS_BAR_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .gap(ui_rem(16.))
        .px(ui_rem(14.))
        // Never wraps: the location (ellipsis), meters and palette hint shrink; the counts keep
        // their width, so the approvals count is never the one clipped.
        .overflow_hidden()
        .whitespace_nowrap()
        .bg(rgb(canvas_color(&p)))
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.muted))
        .rounded_bl(px(corners.bottom_left))
        .rounded_br(px(corners.bottom_right))
        .child(
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .children(conn.map(|c| env_dot(c.env_tag, cx)))
                .child(div().min_w_0().truncate().child(location)),
        )
        .children(conn.map(|c| access_pill(c.access_mode, cx)))
        .child(div().flex_none().child(agents_label(agents)))
        .when(needs_you > 0, |d| {
            d.child(
                div()
                    .id("status-approvals")
                    .flex_none()
                    .text_color(rgb(p.warning))
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        // Pending approvals open the dock; else the first Needs-you agent.
                        let agent = this.agent_order().into_iter().find(|id| {
                            this.agents
                                .get(id)
                                .is_some_and(|a| a.tracker.state() == AgentState::NeedsYou)
                        });
                        match agent {
                            Some(id) if !approvals => this.focus_agent(&id, window, cx),
                            _ => this.open_right_dock_tab(RightDockTab::Approvals, cx),
                        }
                    }))
                    .child(trf!("{count} needs you", count = needs_you)),
            )
        })
        .child(div().flex_1())
        .when(shell.ui_prefs.ai_usage.show_bottom_bar, |d| {
            let open = shell.usage_popover_open;
            let weak = cx.entity().downgrade();
            let meters = div()
                .id("status-usage")
                .cursor_pointer()
                .child(render_status_meters(shell, cx))
                .into_any_element();
            d.child(
                div().min_w_0().overflow_hidden().child(
                    Popover::new("ai-usage-popover")
                        .anchor(Anchor::BottomRight)
                        .appearance(false)
                        .overlay_closable(true)
                        .open(open)
                        .on_open_change(move |open, _, cx| {
                            weak.update(cx, |this, cx| this.set_usage_popover_open(*open, cx))
                                .ok();
                        })
                        .trigger(CellAnchor(meters))
                        .when(open, |pop| pop.child(render_usage_popover(shell, cx))),
                ),
            )
        })
        .children(shell.update.chip_label().map(|label| {
            div()
                .id("status-update")
                .flex_none()
                .text_color(rgb(p.accent))
                .cursor_pointer()
                .hover(|s| s.underline())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.show_update_card(cx)))
                .child(label)
        }))
        .child(
            div()
                .id("status-palette")
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap_1p5()
                .cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.open_palette(None, window, cx);
                }))
                .child(kbd("Ctrl K", cx))
                .child(tr("commands")),
        )
}

/// `1 agent`, `N agents`.
fn agents_label(n: usize) -> String {
    if n == 1 { tr("1 agent").into() } else { trf!("{count} agents", count = n) }
}

#[cfg(test)]
mod tests {
    use super::agents_label;

    #[test]
    fn agents_label_is_singular_for_one() {
        assert_eq!(agents_label(0), "0 agents");
        assert_eq!(agents_label(1), "1 agent");
        assert_eq!(agents_label(2), "2 agents");
    }
}
