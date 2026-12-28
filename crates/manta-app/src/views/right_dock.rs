//! Right panel: a card hosting one of three panels (`Inspector`, `Approvals`, `History`),
//! switched by the toggles at the right of the workspace tab row.

use manta_app::i18n::tr;
use manta_app::trf;
use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::{
    APPROVALS_EMPTY_TEXT, HistoryEntry, RightDockTab, is_docked_session, waiting_count,
};
use manta_app::ui::brand::{IconRef, agent_icon};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt as _, pane_header_frame, ui_rem};
use manta_app::ui::components::{empty_view, icon_button};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::{TAB_HEIGHT, TypeRole};
use manta_core::approval::ApprovalRecord;
use manta_core::connection::EnvTag;

use crate::panes::Shell;
use crate::panes::workspace_pane::CARD_CONTENT_INSET;
use crate::views::approval_drawer::{self, ApprovalCard};

enum ApprovalDrawerEntry {
    Card {
        id: String,
        card: Entity<ApprovalCard>,
    },
    DockedPlaceholder {
        record: ApprovalRecord,
        env_tag: EnvTag,
        agent_icon: IconRef,
    },
}

/// Every pending/flashing card, active worktree first, paired with the global waiting count.
/// Docked agent sessions yield clickable placeholder rows so their live `Entity<ApprovalCard>`
/// is never painted twice in the same frame.
fn collect_approvals(shell: &Shell) -> (Vec<ApprovalDrawerEntry>, usize) {
    let records = shell.state.ordered_cards();
    let waiting = waiting_count(records.iter().copied());
    let entries = records
        .into_iter()
        .filter_map(|r| {
            if is_docked_session(&r.request.agent_session_id, &shell.docked_approval_sessions) {
                let env_tag = shell.connection_env_tag(&r.request.worktree.connection_id);
                let icon = shell
                    .agents
                    .get(&r.request.agent_session_id)
                    .map_or(IconName::Bot.into(), |a| agent_icon(&a.id));
                Some(ApprovalDrawerEntry::DockedPlaceholder {
                    record: r.clone(),
                    env_tag,
                    agent_icon: icon,
                })
            } else {
                let id = r.request.id.clone();
                shell
                    .cards
                    .get(&id)
                    .map(|(card, _)| ApprovalDrawerEntry::Card {
                        id,
                        card: card.clone(),
                    })
            }
        })
        .collect();
    (entries, waiting)
}

/// The agent audit trail: the active worktree's, or every worktree's with none active; entries
/// still shown as a finished card are left out.
fn collect_history(shell: &Shell) -> Vec<&HistoryEntry> {
    let mut worktrees: Vec<_> = match shell.state.active_worktree_key() {
        Some(k) => shell.state.worktrees().filter(|(wk, _)| *wk == k).collect(),
        None => shell.state.worktrees().collect(),
    };
    worktrees.sort_by(|(a, _), (b, _)| {
        (&a.connection_id, &a.database).cmp(&(&b.connection_id, &b.database))
    });
    let flashing: Vec<&str> = worktrees
        .iter()
        .flat_map(|(_, wt)| wt.finished_cards.iter().map(|c| c.record.request.id.as_str()))
        .collect();
    worktrees
        .iter()
        .flat_map(|(_, wt)| wt.session_history.iter())
        .filter(|h| h.approval_id.as_deref().is_none_or(|id| !flashing.contains(&id)))
        .collect()
}

/// One pill per panel for the tab row, centred on the bottom `TAB_HEIGHT` band so it lines up
/// with the workspace tabs and sidebar header. The active pill is filled; Approvals carries the
/// pending count so a waiting approval is always visible, whether or not the panel is open.
pub fn panel_toggles(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let waiting = waiting_count(shell.state.ordered_cards());
    div()
        .flex()
        .flex_none()
        .self_end()
        .h(ui_rem(TAB_HEIGHT))
        .items_center()
        .gap_1()
        .children(RightDockTab::ALL.into_iter().map(|t| {
            let active = shell.right_dock.open && shell.right_dock.tab == t;
            div()
                .id(SharedString::from(format!("right-panel-toggle-{}", t.key())))
                .h(ui_rem(28.))
                .px(ui_rem(9.))
                .flex()
                .items_center()
                .gap(ui_rem(6.))
                .corner_md()
                .type_role(TypeRole::Control)
                .text_color(rgb(if active { p.text } else { p.muted }))
                .cursor_pointer()
                .when(active, |d| d.bg(rgb(p.selected)))
                .hover(|s| s.bg(rgb(p.hover)))
                .child(t.label())
                .when(t == RightDockTab::Approvals && waiting > 0, |d| {
                    d.child(
                        div()
                            .px_1p5()
                            .rounded_full()
                            .bg(rgb(p.accent_fill))
                            .text_color(rgb(p.on_accent))
                            .type_role(TypeRole::Micro)
                            .child(waiting.to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_right_dock_tab(t, cx);
                }))
        }))
}

pub fn render(shell: &Shell, inspector: Option<AnyElement>, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let tab = shell.right_dock.tab;
    let (cards, waiting) = collect_approvals(shell);
    let subtitle = match tab {
        RightDockTab::Approvals => (waiting > 0).then(|| trf!("{n} waiting", n = waiting)),
        _ => None,
    };

    let header = pane_header_frame()
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.text))
                .child(tab.label()),
        )
        .children(subtitle.map(|s| div().min_w_0().truncate().text_color(rgb(p.muted)).child(s)))
        .child(div().flex_1().min_w_0())
        .child(
            icon_button(
                "right-dock-close",
                IconName::Close,
                tr("Close Right Panel (Ctrl+Shift+B)"),
            )
            .size(ButtonSize::IconSm)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.close_right_dock(cx);
            })),
        );

    let placeholder = |text: &'static str| {
        div()
            .flex_1()
            .min_h_0()
            .child(empty_view(IconName::PanelRightOpen, text, cx))
    };
    let body = match tab {
        RightDockTab::History => approval_drawer::history_list(&collect_history(shell), cx),
        RightDockTab::Inspector => match inspector {
            Some(el) => div().flex_1().min_h_0().flex().flex_col().child(el),
            None => placeholder(tr("Select a cell, table, or session to inspect")),
        },
        RightDockTab::Approvals => {
            // A decided card is no longer a review target, so its highlight lapses with it.
            let highlighted = shell
                .highlighted_approval
                .as_deref()
                .filter(|id| shell.state.review_target_index(id).is_some());
            let items = cards
                .into_iter()
                .map(|entry| match entry {
                    ApprovalDrawerEntry::Card { id, card } => (id, card.into_any_element()),
                    ApprovalDrawerEntry::DockedPlaceholder {
                        record,
                        env_tag,
                        agent_icon,
                    } => {
                        let id = record.request.id.clone();
                        let session_id = record.request.agent_session_id.clone();
                        let click_id = id.clone();
                        let row = approval_drawer::docked_placeholder_row(
                            &record,
                            env_tag,
                            agent_icon,
                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.focus_docked_approval(
                                    session_id.clone(),
                                    click_id.clone(),
                                    window,
                                    cx,
                                );
                            }),
                            cx,
                        )
                        .into_any_element();
                        (id, row)
                    }
                })
                .collect();
            approval_drawer::content(
                cx,
                items,
                highlighted,
                &shell.approvals_scroll,
                tr(APPROVALS_EMPTY_TEXT),
            )
        }
    };

    div().size_full().child(
        div()
            .id("right-dock")
            .track_focus(&shell.right_dock_focus)
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| this.close_right_dock(cx)))
            .child(header)
            .child(body.pb(px(CARD_CONTENT_INSET))),
    )
}
