//! Right panel: a card hosting one of five panels (`Database`, `Inspector`, `Approvals`,
//! `History`, `Usage`), switched by the toggles at the right of the workspace tab row.

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::{APPROVALS_EMPTY_TEXT, RightDockTab, waiting_count};
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt as _, pane_header_frame};
use manta_app::ui::components::{empty_view, icon_button};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::TypeRole;

use crate::panes::{Shell, database_panel};
use crate::panes::workspace_pane::CARD_CONTENT_INSET;
use crate::views::approval_drawer::{self, ApprovalCard};

/// Every pending card, active worktree first, paired with the waiting count.
fn collect_approvals(shell: &Shell) -> (Vec<Entity<ApprovalCard>>, usize) {
    let records = shell.state.ordered_cards();
    let waiting = waiting_count(records.iter().copied());
    let cards = records
        .into_iter()
        .filter_map(|r| shell.cards.get(&r.request.id).map(|(card, _)| card.clone()))
        .collect();
    (cards, waiting)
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
        None => (tab == RightDockTab::Approvals && waiting > 0).then(|| format!("{waiting} waiting")),
    };

    let header = pane_header_frame(&p)
        .child(
            div()
                .type_role(TypeRole::Body)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(p.text))
                .child(tab.label()),
        )
        .children(subtitle.map(|s| div().text_color(rgb(p.muted)).child(s)))
        .child(div().flex_1().min_w_0())
        .children(db_header.map(|(_, key)| {
            icon_button("database-refresh", IconName::RefreshCw, "Refresh objects")
                .xsmall()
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
            .xsmall()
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
        RightDockTab::History | RightDockTab::Usage => placeholder(tab.label()),
        RightDockTab::Inspector => match inspector {
            Some(el) => div().flex_1().min_h_0().flex().flex_col().child(el),
            None => placeholder("Select a cell, table, or session to inspect"),
        },
        RightDockTab::Approvals => approval_drawer::content(cx, cards, APPROVALS_EMPTY_TEXT),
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
