//! Title bar (38px): column collapse toggles and the app mark on the left, the search field
//! that opens the command palette in the centre, the approvals button on the right.
//! Settings has no screen yet, so its icon is not shown.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::components::{icon_button, kbd};
use manta_app::ui::theme_runtime::palette;

use crate::panes::Shell;

/// `pending`: approvals waiting for a decision in any worktree (shown as a count badge).
pub fn render(
    connections_collapsed: bool,
    worktree_collapsed: bool,
    pending: usize,
    cx: &mut Context<Shell>,
) -> Div {
    let p = palette(cx);
    let (connections_icon, connections_tip) = if connections_collapsed {
        (IconName::PanelLeftOpen, "Show connections (Ctrl+B)")
    } else {
        (IconName::PanelLeftClose, "Hide connections (Ctrl+B)")
    };
    let (worktree_icon, worktree_tip) = if worktree_collapsed {
        (
            IconName::PanelRightOpen,
            "Show database tree (Ctrl+Shift+B)",
        )
    } else {
        (
            IconName::PanelRightClose,
            "Hide database tree (Ctrl+Shift+B)",
        )
    };
    let left = div()
        .flex_1()
        .flex()
        .items_center()
        .gap_1()
        .child(
            icon_button("toggle-connections", connections_icon, connections_tip)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_connections(cx))),
        )
        .child(
            icon_button("toggle-worktree", worktree_icon, worktree_tip)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_worktree(cx))),
        )
        .child(
            div()
                .ml_2()
                .flex()
                .items_center()
                .gap_1p5()
                .font_weight(FontWeight::SEMIBOLD)
                .child(div().size(px(16.)).rounded(px(5.)).bg(linear_gradient(
                    135.,
                    linear_color_stop(rgb(p.accent), 0.),
                    linear_color_stop(rgb(p.accent_fill), 1.),
                )))
                .child("Manta"),
        );
    let search = div()
        .id("title-search")
        .flex_none()
        .w(px(320.))
        .flex()
        .items_center()
        .gap_1p5()
        .px(px(10.))
        .py(px(5.))
        .rounded(px(7.))
        .border_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.popover))
        .text_color(rgb(p.muted))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)))
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_palette(cx)))
        .child(Icon::new(IconName::Search).size(px(12.)))
        .child(
            div()
                .flex_1()
                .truncate()
                .child("Search tables, queries, agents…"),
        )
        .child(kbd("Ctrl+K", cx));
    let approvals = div()
        .relative()
        .child(
            icon_button(
                "title-approvals",
                IconName::Shield,
                "Approvals (Ctrl+Shift+A)",
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_approvals(cx))),
        )
        .when(pending > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(-3.))
                    .right(px(-3.))
                    .min_w(px(14.))
                    .h(px(14.))
                    .px(px(3.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(p.accent_fill))
                    .text_color(rgb(p.on_accent))
                    .text_size(px(9.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(pending.to_string()),
            )
        });
    div()
        .flex_none()
        .h(px(38.))
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .bg(rgb(p.bg))
        .border_b_1()
        .border_color(rgb(p.border))
        .text_size(px(12.))
        .child(left)
        .child(search)
        .child(
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_end()
                .child(approvals),
        )
}
