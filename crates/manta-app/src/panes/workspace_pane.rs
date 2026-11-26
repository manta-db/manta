//! Center pane: the active worktree's tab strip with the `+ Query` button and the `+ AI Agent`
//! dropdown, and its panes laid out by the split tree. Agent tabs host a terminal, Table and
//! Schema tabs a [`TableView`](crate::views::tabular_grid::TableView), Query tabs a
//! [`QueryView`](crate::views::query_editor::QueryView), Result tabs a
//! [`ResultGrid`](crate::views::result_grid::ResultGrid).
//!
//! Approval cards dock under their agent's pane while it is visible; the others open the
//! approval drawer on the right, which also holds the session history.

use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Selectable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::state::{SplitAxis, SplitNode, TabId, TabKind, TabState, WorktreeState};
use manta_app::ui::chrome::empty_state;
use manta_app::ui::theme_runtime::palette;
use manta_core::agent::AgentKind;
use manta_core::connection::WorktreeKey;

use super::Shell;
use crate::views::approval_drawer::{self, ApprovalCard};

/// Agent sessions whose tab is visible in the worktree's layout.
fn visible_sessions(worktree: &WorktreeState) -> Vec<&str> {
    let leaves = worktree.split_root.leaves();
    worktree
        .tabs
        .iter()
        .filter(|t| leaves.contains(&t.id))
        .filter_map(|t| match &t.kind {
            TabKind::Agent { agent_session_id } => Some(agent_session_id.as_str()),
            _ => None,
        })
        .collect()
}

/// Card views of the worktree's approvals for which `keep(agent_session_id)` holds.
fn card_views(
    shell: &Shell,
    worktree: &WorktreeState,
    keep: impl Fn(&str) -> bool,
) -> Vec<Entity<ApprovalCard>> {
    worktree
        .cards()
        .filter(|r| keep(&r.request.agent_session_id))
        .filter_map(|r| shell.cards.get(&r.request.id).map(|(card, _)| card.clone()))
        .collect()
}

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> impl IntoElement {
    let p = palette(cx);
    let pane = div().size_full().flex().flex_col().bg(rgb(p.panel));
    let (Some(key), Some(worktree)) = (
        shell.state.active_worktree_key(),
        shell.state.active_worktree(),
    ) else {
        return pane.child(empty_state(p, "Select a database to open its workspace"));
    };
    let body = if worktree.tabs.is_empty() {
        let connection = shell
            .connection(&key.connection_id)
            .map_or(key.connection_id.as_str(), |c| c.name.as_str());
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .child(
                div()
                    .text_lg()
                    .child(format!("{connection} / {}", key.database)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child("No open tabs — open a table from the tree, + Query or + AI Agent"),
            )
            .into_any_element()
    } else {
        layout(shell, key, worktree, &worktree.split_root, cx)
    };
    let docked = visible_sessions(worktree);
    let undocked = card_views(shell, worktree, |s| !docked.contains(&s));
    let drawer = (!undocked.is_empty() || shell.drawer_open).then(|| {
        let flashing: Vec<&str> = worktree
            .finished_cards
            .iter()
            .map(|c| c.record.request.id.as_str())
            .collect();
        let history = worktree
            .session_history
            .iter()
            .filter(|h| {
                h.approval_id
                    .as_deref()
                    .is_none_or(|id| !flashing.contains(&id))
            })
            .collect();
        approval_drawer::drawer(
            p,
            undocked,
            history,
            shell.history_open,
            cx.listener(|this, _: &ClickEvent, _, cx| {
                this.history_open = !this.history_open;
                cx.notify();
            }),
        )
    });
    pane.child(tab_strip(shell, key, worktree, cx))
        .when_some(shell.agent_error.clone(), |d, err| {
            d.child(
                div()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .text_xs()
                    .text_color(rgb(p.danger))
                    .child(err),
            )
        })
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(div().flex_1().min_w_0().h_full().child(body))
                .children(drawer),
        )
}

fn tab_label(shell: &Shell, tab: &TabState) -> String {
    match &tab.kind {
        TabKind::Agent { agent_session_id } => shell
            .agent_label(agent_session_id)
            .unwrap_or_else(|| tab.title.clone()),
        _ => tab.title.clone(),
    }
}

fn tab_strip(
    shell: &Shell,
    key: &WorktreeKey,
    worktree: &WorktreeState,
    cx: &mut Context<Shell>,
) -> Div {
    let p = palette(cx);
    let tabs = worktree.tabs.iter().map(|tab| {
        let active = worktree.active_tab == Some(tab.id);
        let (activate_key, close_key, id) = (key.clone(), key.clone(), tab.id);
        div()
            .id(SharedString::from(format!("tab-{}", tab.id.0)))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_r_1()
            .border_color(rgb(p.border))
            .text_sm()
            .cursor_pointer()
            .when(active, |d| d.bg(rgb(p.selected)))
            .when(!active, |d| d.hover(|s| s.bg(rgb(p.hover))))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.activate_tab(&activate_key, id, window, cx);
            }))
            .child(
                div()
                    .max_w(px(260.))
                    .truncate()
                    .child(tab_label(shell, tab)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("close-tab-{}", tab.id.0)))
                    .px_1()
                    .rounded_sm()
                    .text_color(rgb(p.muted))
                    .hover(|s| s.bg(rgb(p.hover)))
                    .child("×")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.close_tab(&close_key, id, cx);
                    })),
            )
    });
    div()
        .flex()
        .flex_none()
        .items_center()
        .bg(rgb(p.tabbar))
        .border_b_1()
        .border_color(rgb(p.border))
        .child(
            div()
                .id("tab-strip")
                .flex()
                .flex_1()
                .min_w_0()
                .overflow_x_scroll()
                .children(tabs),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_2()
                .child(
                    Button::new("toggle-approvals")
                        .label(match worktree.pending_count() {
                            0 => "Approvals".to_string(),
                            n => format!("Approvals ({n})"),
                        })
                        .small()
                        .ghost()
                        .selected(shell.drawer_open)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.drawer_open = !this.drawer_open;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("add-query")
                        .label("+ Query")
                        .small()
                        .ghost()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_query(cx))),
                )
                .child(agent_menu(shell, cx)),
        )
}

/// `+ AI Agent`: detected Claude Code / Codex, a custom command, and tab-or-split.
fn agent_menu(shell: &Shell, cx: &mut Context<Shell>) -> Popover {
    let p = palette(cx);
    let menu = &shell.agent_menu;
    let weak = cx.entity().downgrade();
    let agents = menu.detected.iter().map(|&(kind, name, found)| {
        Button::new(SharedString::from(format!("launch-{name}")))
            .label(if found {
                name.to_string()
            } else {
                format!("{name} — not found")
            })
            .small()
            .ghost()
            .w_full()
            .disabled(!found)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.launch_agent(kind, window, cx);
            }))
    });
    Popover::new("agent-menu")
        .anchor(Anchor::TopRight)
        .open(menu.open)
        .on_open_change(move |open, _, cx| {
            weak.update(cx, |shell, cx| shell.set_agent_menu_open(*open, cx))
                .ok();
        })
        .trigger(
            Button::new("add-agent")
                .label("+ AI Agent")
                .small()
                .ghost()
                .selected(menu.open),
        )
        .child(
            div()
                .w(px(280.))
                .flex()
                .flex_col()
                .gap_1()
                .children(agents)
                .child(
                    div()
                        .pt_2()
                        .mt_1()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("Custom command…"),
                )
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(div().flex_1().child(Input::new(&menu.custom).small()))
                        .child(
                            Button::new("launch-custom")
                                .label("Launch")
                                .small()
                                .outline()
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.launch_agent(AgentKind::Custom, window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .pt_2()
                        .mt_1()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .child(
                            Switch::new("agent-split")
                                .checked(menu.split)
                                .label("Split right of the active tab")
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.agent_menu.split = *checked;
                                    cx.notify();
                                })),
                        ),
                ),
        )
}

/// Renders the split tree; `Horizontal` lays children out side by side.
fn layout(
    shell: &Shell,
    key: &WorktreeKey,
    worktree: &WorktreeState,
    node: &SplitNode,
    cx: &mut Context<Shell>,
) -> AnyElement {
    match node {
        SplitNode::Leaf(id) => pane(shell, key, worktree, *id, cx),
        SplitNode::Split { axis, children } => div()
            .size_full()
            .flex()
            .when(*axis == SplitAxis::Vertical, |d| d.flex_col())
            .children(children.iter().map(|child| {
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(layout(shell, key, worktree, child, cx))
            }))
            .into_any_element(),
    }
}

fn pane(
    shell: &Shell,
    key: &WorktreeKey,
    worktree: &WorktreeState,
    id: TabId,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let p = palette(cx);
    let Some(tab) = worktree.tabs.iter().find(|t| t.id == id) else {
        return div().into_any_element();
    };
    let content = match &tab.kind {
        TabKind::Agent { agent_session_id } => {
            let agent = match shell.agents.get(agent_session_id) {
                Some(agent) => agent.render(p).into_any_element(),
                None => empty_state(p, "This agent is no longer running").into_any_element(),
            };
            let cards = card_views(shell, worktree, |s| s == agent_session_id);
            if cards.is_empty() {
                agent
            } else {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().flex_1().min_h_0().child(agent))
                    .child(
                        approval_drawer::card_stack(
                            SharedString::from(format!("docked-cards-{}", id.0)),
                            cards,
                        )
                        .flex_none()
                        .max_h(relative(0.6))
                        .border_t_1()
                        .border_color(rgb(p.border)),
                    )
                    .into_any_element()
            }
        }
        TabKind::Table { .. } | TabKind::Schema { .. } => {
            match shell.tables.get(&(key.clone(), id)) {
                Some(view) => view.clone().into_any_element(),
                None => empty_state(p, "Loading…").into_any_element(),
            }
        }
        TabKind::Query { .. } => match shell.queries.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(p, "Loading…").into_any_element(),
        },
        TabKind::Result { .. } => match shell.results.get(&(key.clone(), id)) {
            Some(view) => view.clone().into_any_element(),
            None => empty_state(p, "Loading…").into_any_element(),
        },
    };
    let active = worktree.active_tab == Some(id) && worktree.split_root.leaves().len() > 1;
    let target = key.clone();
    div()
        .size_full()
        .border_1()
        .border_color(rgb(if active { p.selected } else { p.panel }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                if this.state.worktree_mut(&target).active_tab != Some(id) {
                    this.state.worktree_mut(&target).activate_tab(id);
                    cx.notify();
                }
            }),
        )
        .child(content)
        .into_any_element()
}
