//! Unified Right Dock (`360px` default, `280..560px` resizable) hosting contextual
//! `Inspector` and undocked `Approvals` tabs under a `34px` `SectionTabs` header.

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::*;
use manta_app::state::{HistoryEntry, RightDockTab, drawer_empty_text, waiting_count};
use manta_app::ui::chrome::{section_tab_item, ui_rem};
use manta_app::ui::components::{empty_view, icon_button};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::TAB_STRIP_HEIGHT;
use manta_core::approval::ApprovalRecord;

use crate::panes::Shell;
use crate::views::approval_drawer::{self, ApprovalCard};

/// Snapshot of undocked approvals and session history rendered by the `Approvals` tab.
struct ApprovalsViewData<'a> {
    cards: Vec<Entity<ApprovalCard>>,
    waiting: usize,
    docked_waiting: usize,
    history: Vec<&'a HistoryEntry>,
}

fn collect_approvals_data<'a>(shell: &'a Shell) -> ApprovalsViewData<'a> {
    let mut undocked_records: Vec<&ApprovalRecord> = Vec::new();
    let docked_waiting;
    let mut flashing: Vec<&str> = Vec::new();
    let mut history: Vec<&HistoryEntry> = Vec::new();

    if let (Some(active_key), Some(active_wt)) = (
        shell.state.active_worktree_key(),
        shell.state.active_worktree(),
    ) {
        let docked = active_wt.visible_agent_sessions();
        docked_waiting = waiting_count(
            active_wt
                .cards()
                .filter(|r| docked.contains(&r.request.agent_session_id.as_str())),
        );
        undocked_records.extend(
            active_wt
                .cards()
                .filter(|r| !docked.contains(&r.request.agent_session_id.as_str())),
        );
        let mut others: Vec<_> = shell
            .state
            .worktrees()
            .filter(|(wk, _)| *wk != active_key)
            .collect();
        others.sort_by(|(a, _), (b, _)| {
            (&a.connection_id, &a.database).cmp(&(&b.connection_id, &b.database))
        });
        for (_, wt) in others {
            undocked_records.extend(wt.cards());
        }
        flashing.extend(
            active_wt
                .finished_cards
                .iter()
                .map(|c| c.record.request.id.as_str()),
        );
        history.extend(active_wt.session_history.iter().filter(|h| {
            h.approval_id
                .as_deref()
                .is_none_or(|id| !flashing.contains(&id))
        }));
    } else {
        docked_waiting = 0;
        let mut worktrees: Vec<_> = shell.state.worktrees().collect();
        worktrees.sort_by(|(a, _), (b, _)| {
            (&a.connection_id, &a.database).cmp(&(&b.connection_id, &b.database))
        });
        for (_, wt) in &worktrees {
            undocked_records.extend(wt.cards());
            flashing.extend(
                wt.finished_cards
                    .iter()
                    .map(|c| c.record.request.id.as_str()),
            );
        }
        for (_, wt) in &worktrees {
            history.extend(wt.session_history.iter().filter(|h| {
                h.approval_id
                    .as_deref()
                    .is_none_or(|id| !flashing.contains(&id))
            }));
        }
    }

    let waiting = waiting_count(undocked_records.iter().copied());
    let cards = undocked_records
        .into_iter()
        .filter_map(|r| shell.cards.get(&r.request.id).map(|(card, _)| card.clone()))
        .collect();

    ApprovalsViewData {
        cards,
        waiting,
        docked_waiting,
        history,
    }
}

pub fn render(shell: &Shell, inspector: Option<AnyElement>, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let data = collect_approvals_data(shell);
    let active_tab = shell.right_dock.tab;

    let header = div()
        .h(ui_rem(TAB_STRIP_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .pr_1p5()
        .bg(rgb(p.tabbar))
        .border_b_1()
        .border_color(rgb(p.border))
        .child(
            section_tab_item(
                "right-dock-tab-inspector",
                "Inspector",
                None,
                false,
                active_tab == RightDockTab::Inspector,
                false,
                &p,
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.open_right_dock_tab(RightDockTab::Inspector, cx);
            })),
        )
        .child(
            section_tab_item(
                "right-dock-tab-approvals",
                "Approvals",
                (data.waiting > 0).then_some(data.waiting),
                false,
                active_tab == RightDockTab::Approvals,
                true,
                &p,
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.open_right_dock_tab(RightDockTab::Approvals, cx);
            })),
        )
        .child(div().flex_1())
        .child(
            icon_button(
                "right-dock-close",
                IconName::Close,
                "Close Right Dock (Ctrl+Shift+B)",
            )
            .xsmall()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.close_right_dock(cx);
            })),
        );

    let body = match active_tab {
        RightDockTab::Inspector => match inspector {
            Some(el) => div().flex_1().min_h_0().flex().flex_col().child(el),
            None => div().flex_1().min_h_0().child(empty_view(
                IconName::PanelRightOpen,
                "Select a cell, table, or session to inspect",
                cx,
            )),
        },
        RightDockTab::Approvals => {
            let toggle_history = cx.listener(|this, _: &ClickEvent, _, cx| {
                this.history_open = !this.history_open;
                cx.notify();
            });
            approval_drawer::content(
                cx,
                data.cards,
                drawer_empty_text(data.docked_waiting),
                data.history,
                shell.history_open,
                toggle_history,
            )
        }
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(p.sidebar2))
        .border_l_1()
        .border_color(rgb(p.border))
        .child(
            div()
                .id("right-dock")
                .track_focus(&shell.right_dock_focus)
                .size_full()
                .flex()
                .flex_col()
                .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| this.close_right_dock(cx)))
                .child(header)
                .child(body),
        )
}
