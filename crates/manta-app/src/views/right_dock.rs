//! Right panel: a card hosting one of five panels (`Database`, `Inspector`, `Approvals`,
//! `History`, `Usage`), switched by the toggles at the right of the workspace tab row.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::{APPROVALS_EMPTY_TEXT, HistoryEntry, RightDockTab, waiting_count};
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt as _, pane_header_frame};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{empty_view, icon_button};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::TypeRole;

use crate::panes::{Shell, database_panel};
use crate::panes::workspace_pane::CARD_CONTENT_INSET;
use crate::views::approval_drawer::{self, ApprovalCard};

/// Every pending card, active worktree first, paired with the waiting count.
fn collect_approvals(shell: &Shell) -> (Vec<(String, Entity<ApprovalCard>)>, usize) {
    let records = shell.state.ordered_cards();
    let waiting = waiting_count(records.iter().copied());
    let cards = records
        .into_iter()
        .filter_map(|r| {
            let id = r.request.id.clone();
            shell.cards.get(&id).map(|(card, _)| (id, card.clone()))
        })
        .collect();
    (cards, waiting)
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

/// One pill per panel for the tab row. The active pill is filled; Approvals carries the pending
/// count so a waiting approval is always visible, whether or not the panel is open.
pub fn panel_toggles(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let waiting = waiting_count(shell.state.ordered_cards());
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .children(RightDockTab::ALL.into_iter().map(|t| {
            let active = shell.right_dock.open && shell.right_dock.tab == t;
            div()
                .id(SharedString::from(format!("right-panel-toggle-{}", t.key())))
                .h(px(28.))
                .px_2()
                .flex()
                .items_center()
                .gap_1p5()
                .corner_md()
                .type_role(TypeRole::Body)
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

pub fn render(
    shell: &Shell,
    inspector: Option<AnyElement>,
    database: Option<AnyElement>,
    cx: &mut Context<Shell>,
) -> Div {
    let p = palette(cx);
    let tab = shell.right_dock.tab;
    let (cards, waiting) = collect_approvals(shell);
    let db_header = (tab == RightDockTab::Database)
        .then(|| database_panel::header_info(shell))
        .flatten();
    let subtitle = match &db_header {
        Some((s, _)) => Some(s.clone()),
        None => match tab {
            RightDockTab::Approvals => (waiting > 0).then(|| format!("{waiting} waiting")),
            RightDockTab::Usage => Some(format!("{} agents", shell.usage_tracked_providers().len())),
            _ => None,
        },
    };

    let header = pane_header_frame()
        .child(
            div()
                .type_role(TypeRole::Body)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(p.text))
                .child(tab.label()),
        )
        .children(subtitle.map(|s| div().min_w_0().truncate().text_color(rgb(p.muted)).child(s)))
        .child(div().flex_1().min_w_0())
        .children(db_header.and_then(|(_, key)| key).map(|key| {
            icon_button("database-refresh", IconName::RefreshCw, "Refresh objects")
                .size(ButtonSize::IconSm)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.load_objects(key.clone(), cx);
                }))
        }))
        .child(
            icon_button(
                "right-dock-close",
                IconName::Close,
                "Close Right Panel (Ctrl+Shift+B)",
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
        RightDockTab::Database => match database {
            Some(el) => div().flex_1().min_h_0().flex().flex_col().child(el),
            None => placeholder("Database"),
        },
        RightDockTab::History => approval_drawer::history_list(&collect_history(shell), cx),
        RightDockTab::Usage => super::usage_bar::render_usage_panel(shell, cx),
        RightDockTab::Inspector => match inspector {
            Some(el) => div().flex_1().min_h_0().flex().flex_col().child(el),
            None => placeholder("Select a cell, table, or session to inspect"),
        },
        RightDockTab::Approvals => {
            // A decided card is no longer a review target, so its highlight lapses with it.
            let highlighted = shell
                .highlighted_approval
                .as_deref()
                .filter(|id| shell.state.review_target_index(id).is_some());
            approval_drawer::content(
                cx,
                cards,
                highlighted,
                &shell.approvals_scroll,
                APPROVALS_EMPTY_TEXT,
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
