//! Center pane: `ConnectionHub` when no connection is selected, connecting / SSH host-key /
//! error state while a selected connection has no active database, or the active worktree's
//! panes laid out by the split tree (`Agent`, `Table`, `Schema`, `NewTable`, `Query`, `Result`,
//! `ErDiagram`, `Routine`, `CompareSync`, `ServerDashboard`).
//!
//! Approval cards dock directly under their agent's pane while it is visible; undocked cards
//! live in `RightDock` (`Approvals` tab).

use manta_app::ui::chrome::CornerExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable};
use manta_app::state::{
    DropTarget, GroupId, PaneDrop, SplitAxis, SplitNode, SplitSide, TabGroup, TabId, TabKind,
    TabState, WorktreeState, pane_drop_zone,
};
use manta_app::ui::brand::agent_icon;
use manta_app::ui::chrome::{TypeStyleExt, empty_state, ui_rem};
use manta_app::ui::components::{
    card, empty_view, engine_badge, env_dot, focus_on_press, ghost_button, icon_button,
    outline_button, primary_button,
};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::{TAB_STRIP_HEIGHT, TypeRole};
use manta_core::connection::{ConnectionConfig, WorktreeKey};

use super::Shell;
use crate::views::approval_drawer::{ApprovalCard, card_stack};
use crate::views::connection_hub;
use crate::views::import_status::{self, ImportToastActions};
use crate::views::plus_menu::plus_menu;
use crate::views::routine_view::routine_icon;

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

fn render_agent_error_banner(shell: &Shell, cx: &mut Context<Shell>) -> Option<Div> {
    let err = shell.agent_error.clone()?;
    let p = palette(cx);
    Some(
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(with_alpha(p.danger, 0.08))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .type_role(TypeRole::Body)
                    .text_color(rgb(p.danger))
                    .child(err),
            )
            .child(
                icon_button("dismiss-agent-error", IconName::Close, "Dismiss")
                    .xsmall()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.agent_error = None;
                        cx.notify();
                    })),
            ),
    )
}

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let error_banner = render_agent_error_banner(shell, cx);
    if let Some((view, _)) = &shell.data_file_view {
        return div()
            .size_full()
            .flex()
            .flex_col()
            .children(error_banner)
            .child(div().flex_1().min_h_0().child(view.clone()));
    }
    let p = palette(cx);
    let pane = div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(p.panel))
        .children(error_banner);
    let Some(conn) = shell
        .state
        .selected_connection()
        .and_then(|id| shell.connection(id))
    else {
        return pane.child(div().flex_1().min_h_0().child(connection_hub::render(shell, cx)));
    };
    let (Some(key), Some(worktree)) = (
        shell
            .state
            .active_worktree_key()
            .filter(|k| k.connection_id == conn.id),
        shell.state.active_worktree(),
    ) else {
        return pane.child(render_pending_connection(shell, conn, cx));
    };
    let body = if worktree.tabs.is_empty() {
        empty_view(
            IconName::SquareCode,
            format!("No open tabs in {} / {}", conn.name, key.database),
            cx,
        )
        .child(
            primary_button("empty-new-query", "New query", Some(IconName::Plus))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_query(cx))),
        )
        .into_any_element()
    } else {
        layout(shell, key, worktree, &worktree.split_root, &[], cx)
    };
    let import_state = shell.import_state(key);
    let cancel_key = key.clone();
    let import_strip = import_state.and_then(|st| {
        import_status::render_strip(
            st,
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.cancel_import(&cancel_key, cx);
            }),
            cx,
        )
    });
    let save_key = key.clone();
    let retry_key = key.clone();
    let dismiss_key = key.clone();
    let import_toast = import_state.and_then(|st| {
        import_status::render_toast(
            st,
            ImportToastActions {
                on_save_failed: Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.save_failed_import_artifact(save_key.clone(), window, cx);
                })),
                on_retry: Box::new(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.retry_failed_import(retry_key.clone(), window, cx);
                })),
                on_dismiss: Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.dismiss_import_toast(&dismiss_key, cx);
                })),
            },
            cx,
        )
    });

    // A worktree without tabs has no pane; a bare strip keeps its "+" menu reachable.
    pane.when(worktree.tabs.is_empty(), |d| {
        d.child(
            strip_frame(cx)
                .child(div().flex_1())
                .child(plus_slot(shell, None, cx)),
        )
    })
    .child(
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .child(div().flex_1().min_w_0().h_full().child(body))
            .children(import_toast),
    )
    .children(import_strip)
}

fn render_pending_connection(
    shell: &Shell,
    conn: &ConnectionConfig,
    cx: &mut Context<Shell>,
) -> Div {
    let p = palette(cx);
    let conn_id = conn.id.clone();
    let header = div()
        .flex()
        .items_center()
        .gap_2()
        .child(engine_badge(conn.engine, px(24.), cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .type_role(TypeRole::SectionTitle)
                .truncate()
                .child(conn.name.clone()),
        )
        .child(env_dot(conn.env_tag, cx).flex_none());

    let hub_btn = |id: &'static str| {
        ghost_button(id, "Connection Hub", Some(IconName::Server))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_connection_hub(cx)))
    };

    let body = match shell.databases.get(&conn.id) {
        None | Some(Loadable::Loading) => card(cx)
            .w_full()
            .max_w(ui_rem(460.))
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(header)
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child("Connecting and resolving databases…"),
            )
            .child(div().flex().justify_end().child(hub_btn("center-loading-hub")))
            .into_any_element(),
        Some(Loadable::Failed(err)) => {
            let mut panel = card(cx)
                .w_full()
                .max_w(ui_rem(520.))
                .p_5()
                .flex()
                .flex_col()
                .gap_3()
                .child(header);
            panel = match err {
                LoadError::HostKeyUnknown {
                    host,
                    port,
                    fingerprint,
                    public_key_openssh,
                } => {
                    let (id_trust, h, k) = (
                        conn_id.clone(),
                        host.clone(),
                        public_key_openssh.clone(),
                    );
                    let port = *port;
                    let id_cancel = conn_id.clone();
                    panel
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!("First connection to SSH host {host}:{port}")),
                        )
                        .child(div().type_role(TypeRole::Secondary).text_color(rgb(p.muted)).child(
                            "Its host key is not known yet. Verify that this fingerprint matches the server before trusting it:",
                        ))
                        .child(
                            div()
                                .p_2p5()
                                .corner_md()
                                .bg(rgb(p.bg))
                                .border_1()
                                .border_color(rgb(p.border))
                                .font_family(mono_font(cx))
                                .type_role(TypeRole::Secondary)
                                .child(fingerprint.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(hub_btn("center-ssh-hub"))
                                .child(
                                    ghost_button("center-cancel-host-key", "Cancel", None)
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.cancel_host_key(id_cancel.clone(), cx);
                                        })),
                                )
                                .child(
                                    primary_button(
                                        "center-trust-host-key",
                                        "Trust and connect",
                                        None,
                                    )
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.trust_host_key(
                                            id_trust.clone(),
                                            h.clone(),
                                            port,
                                            k.clone(),
                                            cx,
                                        );
                                    })),
                                ),
                        )
                }
                LoadError::HostKeyMismatch {
                    host,
                    port,
                    fingerprint,
                } => {
                    let id_retry = conn_id.clone();
                    panel
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.warning))
                                .child(format!("SSH host key changed for {host}:{port}")),
                        )
                        .child(div().type_role(TypeRole::Secondary).text_color(rgb(p.muted)).child(
                            "The server's host key does not match the one on record. Verify the fingerprint with your administrator before retrying.",
                        ))
                        .child(
                            div()
                                .p_2p5()
                                .corner_md()
                                .bg(rgb(p.bg))
                                .border_1()
                                .border_color(rgb(p.border))
                                .font_family(mono_font(cx))
                                .type_role(TypeRole::Secondary)
                                .child(fingerprint.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(hub_btn("center-mismatch-hub"))
                                .child(
                                    ghost_button(
                                        SharedString::from(format!(
                                            "center-retry-databases-{conn_id}"
                                        )),
                                        "Retry",
                                        Some(IconName::RefreshCw),
                                    )
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.reconnect(id_retry.clone(), cx);
                                    })),
                                ),
                        )
                }
                LoadError::Other(msg) => {
                    let id_retry = conn_id.clone();
                    let id_edit = conn_id.clone();
                    panel
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .text_color(rgb(p.danger))
                                .child(msg.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(hub_btn("center-err-hub"))
                                .child(
                                    outline_button(
                                        SharedString::from(format!(
                                            "center-edit-connection-{conn_id}"
                                        )),
                                        "Edit Connection…",
                                        Some(IconName::Pencil),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.open_edit_form(id_edit.clone(), window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    ghost_button(
                                        SharedString::from(format!(
                                            "center-retry-databases-{conn_id}"
                                        )),
                                        "Retry",
                                        Some(IconName::RefreshCw),
                                    )
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.reconnect(id_retry.clone(), cx);
                                    })),
                                ),
                        )
                }
            };
            panel.into_any_element()
        }
        Some(Loadable::Ready(dbs)) if dbs.is_empty() => {
            let id_retry = conn_id.clone();
            empty_view(
                IconName::Database,
                format!("No databases found in {}", conn.name),
                cx,
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(hub_btn("center-empty-hub"))
                    .child(
                        ghost_button(
                            SharedString::from(format!("center-reconnect-{conn_id}")),
                            "Reconnect",
                            Some(IconName::RefreshCw),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.reconnect(id_retry.clone(), cx);
                        })),
                    ),
            )
            .into_any_element()
        }
        Some(Loadable::Ready(_)) => empty_view(
            IconName::Database,
            "Select a database to open its workspace",
            cx,
        )
        .into_any_element(),
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p_6()
        .child(body)
}

fn tab_label(shell: &Shell, key: &WorktreeKey, tab: &TabState) -> String {
    match &tab.kind {
        TabKind::Agent { agent_session_id } => shell
            .agent_label(agent_session_id)
            .unwrap_or_else(|| tab.title.clone()),
        TabKind::Cli { .. } => shell
            .cli_tabs
            .get(&(key.clone(), tab.id))
            .map(crate::views::agent_tab::CliTab::label)
            .unwrap_or_else(|| tab.title.clone()),
        _ => tab.title.clone(),
    }
}

fn tab_icon(shell: &Shell, tab: &TabState) -> IconName {
    match &tab.kind {
        TabKind::Agent { agent_session_id } => shell
            .agents
            .get(agent_session_id)
            .map_or(IconName::Terminal, |a| agent_icon(&a.id)),
        TabKind::Cli { .. } => IconName::Terminal,
        TabKind::Table { .. } => IconName::Table,
        TabKind::Schema { .. } | TabKind::NewTable { .. } => IconName::TableProperties,
        TabKind::Query { .. } => IconName::SquareCode,
        TabKind::Result { .. } => IconName::Rows3,
        TabKind::ErDiagram { .. } => IconName::Network,
        TabKind::Routine { routine } => routine_icon(routine.kind),
        TabKind::CompareSync => IconName::GitCompare,
        TabKind::ServerDashboard => IconName::Server,
    }
}

/// Running agents and DB CLI sessions get a green dot after their title; exited ones none.
fn agent_running(shell: &Shell, key: &WorktreeKey, tab: &TabState) -> bool {
    match &tab.kind {
        TabKind::Agent { agent_session_id } => shell
            .agents
            .get(agent_session_id)
            .is_some_and(|a| a.exit.is_none()),
        TabKind::Cli { .. } => shell
            .cli_tabs
            .get(&(key.clone(), tab.id))
            .is_some_and(|c| c.exit.is_none()),
        _ => false,
    }
}

/// Table, Schema, and New Table tabs with uncommitted schema edits get an `accent` dirty dot.
fn schema_dirty(shell: &Shell, key: &WorktreeKey, tab: &TabState, cx: &App) -> bool {
    let slot = (key.clone(), tab.id);
    match &tab.kind {
        TabKind::Table { .. } | TabKind::Schema { .. } => shell
            .tables
            .get(&slot)
            .is_some_and(|(view, _)| view.read(cx).has_dirty_schema(cx)),
        TabKind::NewTable { .. } => shell
            .new_tables
            .get(&slot)
            .is_some_and(|(editor, _)| editor.read(cx).has_changes()),
        _ => false,
    }
}

/// The strip's background row (`TAB_STRIP_HEIGHT` tall, like a tab).
fn strip_frame(cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(ui_rem(TAB_STRIP_HEIGHT))
        .bg(rgb(p.tabbar))
        .border_b_1()
        .border_color(rgb(p.border))
}

/// The "+" menu of `group`'s strip.
fn plus_slot(shell: &Shell, group: Option<GroupId>, cx: &mut Context<Shell>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(ui_rem(TAB_STRIP_HEIGHT))
        .px_1p5()
        .child(plus_menu(shell, &shell.plus_menu, group, cx))
}

/// `group`'s strip: icon + title tabs, then its "+" menu. The shown tab has the `panel` fill
/// and a 2px underline — `accent` in the focused group, grey elsewhere; × shows on the shown
/// tab and on hover. A press on the strip's empty tail focuses the group.
fn tab_strip(
    shell: &Shell,
    key: &WorktreeKey,
    worktree: &WorktreeState,
    group: &TabGroup,
    cx: &mut Context<Shell>,
) -> Div {
    let p = palette(cx);
    let drag_active = cx.has_active_drag();
    let strip_target = match shell.tab_drag.as_ref().and_then(|d| d.target) {
        Some(DropTarget::Strip(g, index)) if drag_active && g == group.id => Some(index),
        _ => None,
    };
    let tabs = group
        .tabs
        .iter()
        .enumerate()
        .filter_map(|(pos, id)| {
            let tab = worktree.tabs.iter().find(|t| t.id == *id)?;
            let shown = group.active == tab.id;
            // Insertion bar: left edge of the tab at the drop index, right edge of the last
            // tab when dropping at the end.
            let bar = match strip_target {
                Some(index) if index == pos => Some(true),
                Some(index) if index == pos + 1 && pos + 1 == group.tabs.len() => Some(false),
                _ => None,
            };
            let dragging = drag_active && shell.tab_drag.as_ref().is_some_and(|d| d.tab == tab.id);
            let payload = DraggedTab {
                key: key.clone(),
                tab: tab.id,
                icon: tab_icon(shell, tab),
                title: tab_label(shell, key, tab).into(),
            };
            let (move_key, group_id) = (key.clone(), group.id);
            let focused = worktree.active_tab == Some(tab.id);
            let (activate_key, close_key, id) = (key.clone(), key.clone(), tab.id);
            let menu_state = TabMenuState {
                can_split: worktree.can_split(tab.id, group.id),
                has_others: group.tabs.len() > 1,
            };
            let name = SharedString::from(format!("tab-{}", tab.id.0));
            Some(
                div()
                    .id(name.clone())
                    .group(name.clone())
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1p5()
                    .h(ui_rem(TAB_STRIP_HEIGHT))
                    .pl_3()
                    .pr_1p5()
                    .border_r_1()
                    .border_color(rgb(p.border))
                    .cursor_pointer()
                    .when(shown, |d| {
                        d.type_role(TypeRole::SectionTitle)
                            .text_color(rgb(p.text))
                            .bg(rgb(p.panel))
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .bottom_0()
                                    .h(px(2.))
                                    .when(focused, |d| d.bg(rgb(p.accent)))
                                    // Grey: `muted` at half strength over the `panel` fill.
                                    .when(!focused, |d| d.bg(rgb(p.muted)).opacity(0.5)),
                            )
                    })
                    .when(!shown, |d| {
                        d.type_role(TypeRole::Body)
                            .text_color(rgb(p.muted))
                            .hover(|s| s.bg(rgb(p.hover)))
                    })
                    .when(dragging, |d| d.opacity(0.4))
                    .when_some(bar, |d, left| {
                        d.child(
                            div()
                                .absolute()
                                .top_1()
                                .bottom_1()
                                .w(px(2.))
                                .bg(rgb(p.accent))
                                .when(left, |d| d.left_0())
                                .when(!left, |d| d.right_0()),
                        )
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.activate_tab(&activate_key, id, window, cx);
                    }))
                    .on_drag(payload, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .on_drag_move(
                        cx.listener(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                            if !e.bounds.contains(&e.event.position) {
                                return;
                            }
                            let dragged = e.drag(cx);
                            if dragged.key != move_key {
                                return;
                            }
                            let tab = dragged.tab;
                            let after = e.event.position.x > e.bounds.center().x;
                            let target = DropTarget::Strip(group_id, pos + usize::from(after));
                            this.set_drop_target(&move_key, tab, Some(target), cx);
                        }),
                    )
                    .context_menu(tab_menu(
                        cx.entity().downgrade(),
                        key.clone(),
                        id,
                        menu_state,
                    ))
                    .child(Icon::new(tab_icon(shell, tab)).size_3p5().flex_none())
                    .child(
                        div()
                            .max_w(ui_rem(260.))
                            .truncate()
                            .child(tab_label(shell, key, tab)),
                    )
                    .when(agent_running(shell, key, tab), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .size(px(6.))
                                .rounded_full()
                                .bg(rgb(p.success)),
                        )
                    })
                    .when(schema_dirty(shell, key, tab, cx), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .size(px(6.))
                                .rounded_full()
                                .bg(rgb(p.accent)),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .when(!shown, |d| {
                                d.opacity(0.).group_hover(name.clone(), |s| s.opacity(1.))
                            })
                            .child(
                                icon_button(
                                    SharedString::from(format!("close-tab-{}", tab.id.0)),
                                    IconName::Close,
                                    "Close tab",
                                )
                                .xsmall()
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.request_close_tab(&close_key, id, window, cx);
                                    },
                                )),
                            ),
                    ),
            )
        })
        .collect::<Vec<_>>();
    let (focus_key, group_id, shown) = (key.clone(), group.id, group.active);
    let (tail_key, len) = (key.clone(), group.tabs.len());
    strip_frame(cx)
        .on_drag_move(
            cx.listener(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                if !e.bounds.contains(&e.event.position) {
                    this.leave_drop_target(
                        |t| matches!(t, DropTarget::Strip(g, _) if *g == group_id),
                        cx,
                    );
                }
            }),
        )
        .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
            this.drop_tab(dragged, group_id, window, cx);
        }))
        .child(
            div()
                .id(SharedString::from(format!("tab-strip-{}", group.id.0)))
                .flex()
                .min_w_0()
                .overflow_x_scroll()
                .children(tabs),
        )
        .child(plus_slot(shell, Some(group.id), cx))
        // The strip's empty tail: dropping here appends.
        .child(
            div()
                .flex_1()
                .h_full()
                // A press on the empty tail focuses the group (an agent's terminal gets the
                // keyboard); tabs and their × handle their own presses.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        this.activate_tab(&focus_key, shown, window, cx);
                    }),
                )
                .on_drag_move(
                    cx.listener(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                        if !e.bounds.contains(&e.event.position) {
                            return;
                        }
                        let dragged = e.drag(cx);
                        if dragged.key != tail_key {
                            return;
                        }
                        let tab = dragged.tab;
                        this.set_drop_target(
                            &tail_key,
                            tab,
                            Some(DropTarget::Strip(group_id, len)),
                            cx,
                        );
                    }),
                ),
        )
}

/// A tab being dragged: what the drop needs, plus the ghost's icon and title.
#[derive(Clone)]
pub(crate) struct DraggedTab {
    pub key: WorktreeKey,
    pub tab: TabId,
    pub icon: IconName,
    pub title: SharedString,
}

/// The ghost that follows the pointer: icon + title on `selected` with `popover_border`.
impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .h(ui_rem(30.))
            .px_3()
            .corner_md()
            .bg(rgb(p.selected))
            .border_1()
            .border_color(rgb(p.popover_border))
            .shadow_lg()
            .type_role(TypeRole::Body)
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(p.text))
            .child(Icon::new(self.icon).size_3p5())
            .child(self.title.clone())
    }
}

/// The tab being dragged and its current drop target.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TabDrag {
    pub tab: TabId,
    pub target: Option<DropTarget>,
}

/// The translucent accent preview of a pane drop: the half becoming the new pane, or all of
/// it for the center.
fn drop_overlay(zone: PaneDrop, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let fill = rgba((p.accent << 8) | 0x38);
    let edge = rgba((p.accent << 8) | 0xcc);
    let overlay = div()
        .absolute()
        .corner_sm()
        .border_1()
        .border_color(edge)
        .bg(fill);
    let inset = px(4.);
    match zone {
        PaneDrop::Center => overlay.top(inset).bottom(inset).left(inset).right(inset),
        PaneDrop::Edge(SplitSide::Left) => overlay
            .top(inset)
            .bottom(inset)
            .left(inset)
            .w(relative(0.5)),
        PaneDrop::Edge(SplitSide::Right) => overlay
            .top(inset)
            .bottom(inset)
            .right(inset)
            .w(relative(0.5)),
        PaneDrop::Edge(SplitSide::Up) => {
            overlay.left(inset).right(inset).top(inset).h(relative(0.5))
        }
        PaneDrop::Edge(SplitSide::Down) => overlay
            .left(inset)
            .right(inset)
            .bottom(inset)
            .h(relative(0.5)),
    }
}

/// What the tab's context menu enables.
#[derive(Clone, Copy)]
struct TabMenuState {
    can_split: bool,
    has_others: bool,
}

/// The tab context menu: Move Tab to Split ▸ Right / Left / Down / Up, Close, Close Others.
/// The split submenu is a disabled row when the tab is alone in its pane.
fn tab_menu(
    shell: WeakEntity<Shell>,
    key: WorktreeKey,
    tab: TabId,
    state: TabMenuState,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, window, cx| {
        let label = "Move Tab to Split";
        let menu = if state.can_split {
            let (shell, key) = (shell.clone(), key.clone());
            menu.submenu_with_icon(
                Some(Icon::new(IconName::Columns2)),
                label,
                window,
                cx,
                move |sub, _, _| {
                    [
                        ("Right", IconName::ArrowRight, SplitSide::Right),
                        ("Left", IconName::ArrowLeft, SplitSide::Left),
                        ("Down", IconName::ArrowDown, SplitSide::Down),
                        ("Up", IconName::ArrowUp, SplitSide::Up),
                    ]
                    .into_iter()
                    .fold(sub, |sub, (text, icon, side)| {
                        let (shell, key) = (shell.clone(), key.clone());
                        sub.item(PopupMenuItem::new(text).icon(icon).on_click(
                            move |_, window, cx| {
                                shell
                                    .update(cx, |shell, cx| {
                                        shell.split_tab(&key, tab, side, window, cx)
                                    })
                                    .ok();
                            },
                        ))
                    })
                },
            )
        } else {
            menu.item(
                PopupMenuItem::new(label)
                    .icon(IconName::Columns2)
                    .disabled(true),
            )
        };
        let (close_shell, close_key) = (shell.clone(), key.clone());
        let (others_shell, others_key) = (shell.clone(), key.clone());
        menu.separator()
            .item(PopupMenuItem::new("Close").icon(IconName::Close).on_click(
                move |_, window, cx| {
                    close_shell
                        .update(cx, |shell, cx| {
                            shell.request_close_tab(&close_key, tab, window, cx)
                        })
                        .ok();
                },
            ))
            .item(
                PopupMenuItem::new("Close Others")
                    .disabled(!state.has_others)
                    .on_click(move |_, _, cx| {
                        others_shell
                            .update(cx, |shell, cx| shell.close_others(&others_key, tab, cx))
                            .ok();
                    }),
            )
    }
}

/// A pane's `content` as a drop target: tracks the zone under the pointer and shows its
/// preview while a tab is dragged over it. The preview is the last child, so it paints over
/// the content (grids and terminals have opaque backgrounds).
fn pane_drop_area(
    shell: &Shell,
    key: &WorktreeKey,
    group: GroupId,
    content: AnyElement,
    cx: &mut Context<Shell>,
) -> Div {
    let zone = match shell.tab_drag.as_ref().and_then(|d| d.target) {
        Some(DropTarget::Pane(g, zone)) if cx.has_active_drag() && g == group => Some(zone),
        _ => None,
    };
    let key = key.clone();
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .on_drag_move(
            cx.listener(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                if !e.bounds.contains(&e.event.position) {
                    this.leave_drop_target(
                        |t| matches!(t, DropTarget::Pane(g, _) if *g == group),
                        cx,
                    );
                    return;
                }
                let dragged = e.drag(cx);
                if dragged.key != key {
                    return;
                }
                let tab = dragged.tab;
                let at = e.event.position - e.bounds.origin;
                let zone = pane_drop_zone(
                    f32::from(at.x),
                    f32::from(at.y),
                    f32::from(e.bounds.size.width),
                    f32::from(e.bounds.size.height),
                );
                this.set_drop_target(&key, tab, Some(DropTarget::Pane(group, zone)), cx);
            }),
        )
        .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
            this.drop_tab(dragged, group, window, cx);
        }))
        .child(content)
        .when_some(zone, |d, zone| d.child(drop_overlay(zone, cx)))
}

/// Renders the split tree; `Horizontal` lays children out side by side.
fn layout(
    shell: &Shell,
    key: &WorktreeKey,
    worktree: &WorktreeState,
    node: &SplitNode,
    path: &[usize],
    cx: &mut Context<Shell>,
) -> AnyElement {
    match node {
        SplitNode::Leaf(group) => div()
            .size_full()
            .flex()
            .flex_col()
            .child(tab_strip(shell, key, worktree, group, cx))
            .child({
                let content = pane(shell, key, worktree, group.active, cx);
                pane_drop_area(shell, key, group.id, content, cx)
            })
            .into_any_element(),
        SplitNode::Split {
            axis,
            sizes,
            children,
        } => {
            let horizontal = *axis == SplitAxis::Horizontal;
            let mut items = Vec::new();
            for (i, (child, size)) in children.iter().zip(sizes).enumerate() {
                if i > 0 {
                    items.push(divider(path, i - 1, horizontal, cx).into_any_element());
                }
                let mut child_path = path.to_vec();
                child_path.push(i);
                items.push(
                    div()
                        .flex_basis(relative(*size))
                        .flex_shrink(1.)
                        .min_w_0()
                        .min_h_0()
                        .when(horizontal, |d| d.h_full())
                        .when(!horizontal, |d| d.w_full())
                        .child(layout(shell, key, worktree, child, &child_path, cx))
                        .into_any_element(),
                );
            }
            let (resize_key, own_path) = (key.clone(), path.to_vec());
            div()
                .size_full()
                .flex()
                .when(!horizontal, |d| d.flex_col())
                .on_drag_move(
                    cx.listener(move |this, e: &DragMoveEvent<DividerDrag>, _, cx| {
                        let drag = e.drag(cx);
                        if drag.path != own_path {
                            return;
                        }
                        let index = drag.index;
                        let (offset, length) = if horizontal {
                            (e.event.position.x - e.bounds.origin.x, e.bounds.size.width)
                        } else {
                            (e.event.position.y - e.bounds.origin.y, e.bounds.size.height)
                        };
                        if f32::from(length) <= 0.0 {
                            return;
                        }
                        let at = f32::from(offset) / f32::from(length);
                        if this
                            .state
                            .worktree_mut(&resize_key)
                            .set_divider(&own_path, index, at)
                        {
                            cx.notify();
                        }
                    }),
                )
                .children(items)
                .into_any_element()
        }
    }
}

/// Dragging a divider: the split (`path` from the root) and the boundary after child `index`.
#[derive(Clone)]
struct DividerDrag {
    path: Vec<usize>,
    index: usize,
}

/// A divider shows no ghost while dragged.
impl Render for DividerDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The 1px line between two panes (2px `accent` while hovered) with a 5px hit area; dragging
/// it resizes the panes on both sides.
fn divider(path: &[usize], index: usize, horizontal: bool, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let id = SharedString::from(format!(
        "divider-{}-{index}",
        path.iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(".")
    ));
    let payload = DividerDrag {
        path: path.to_vec(),
        index,
    };
    let line = div()
        .bg(rgb(p.border))
        .when(horizontal, |d| d.w(px(1.)).h_full())
        .when(!horizontal, |d| d.h(px(1.)).w_full())
        .group_hover(id.clone(), |s| {
            let s = s.bg(rgb(p.accent));
            if horizontal { s.w(px(2.)) } else { s.h(px(2.)) }
        });
    let hit = div()
        .id(id.clone())
        .group(id)
        .absolute()
        .flex()
        .items_center()
        .justify_center()
        .when(horizontal, |d| {
            d.top_0()
                .bottom_0()
                .left(px(-2.))
                .w(px(5.))
                .cursor(CursorStyle::ResizeLeftRight)
        })
        .when(!horizontal, |d| {
            d.left_0()
                .right_0()
                .top(px(-2.))
                .h(px(5.))
                .cursor(CursorStyle::ResizeUpDown)
        })
        .on_drag(payload, |drag, _, _, cx| cx.new(|_| drag.clone()))
        .child(line);
    div()
        .relative()
        .flex_none()
        .bg(rgb(p.border))
        .when(horizontal, |d| d.w(px(1.)).h_full())
        .when(!horizontal, |d| d.h(px(1.)).w_full())
        .child(hit)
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
                Some(agent) => agent.render(cx).into_any_element(),
                None => empty_view(IconName::Bot, "This agent is no longer running", cx)
                    .into_any_element(),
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
                        card_stack(
                            SharedString::from(format!("docked-cards-{}", id.0)),
                            cards,
                        )
                        .flex_none()
                        .max_h(relative(0.6))
                        .bg(rgb(p.terminal_bg))
                        .border_t_1()
                        .border_color(rgb(p.border)),
                    )
                    .into_any_element()
            }
        }
        TabKind::Table { .. } | TabKind::Schema { .. } => {
            match shell.tables.get(&(key.clone(), id)) {
                Some((view, _)) => view.clone().into_any_element(),
                None => empty_state(&p, "Loading…").into_any_element(),
            }
        }
        TabKind::NewTable { .. } => match shell.new_tables.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, "Loading…").into_any_element(),
        },
        TabKind::Query { .. } => match shell.queries.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, "Loading…").into_any_element(),
        },
        TabKind::Result { .. } => match shell.results.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, "Loading…").into_any_element(),
        },
        TabKind::ErDiagram { .. } => match shell.er_diagrams.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, "Loading…").into_any_element(),
        },
        TabKind::Routine { .. } => match shell.routine_views.get(&(key.clone(), id)) {
            Some(view) => view.clone().into_any_element(),
            None => empty_state(&p, "Loading…").into_any_element(),
        },
        TabKind::CompareSync => match shell.compare_syncs.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, "Loading…").into_any_element(),
        },
        TabKind::ServerDashboard => match shell.server_dashboards.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, "Loading…").into_any_element(),
        },
        TabKind::Cli { .. } => match shell.cli_tabs.get(&(key.clone(), id)) {
            Some(cli) => cli.render(cx).into_any_element(),
            None => empty_view(IconName::Terminal, "CLI session ended", cx).into_any_element(),
        },
    };
    let target = key.clone();
    // A press anywhere in an agent's or CLI's pane that no focusable child takes keeps keys
    // going to its terminal.
    let terminal_focus = match &tab.kind {
        TabKind::Agent { agent_session_id } => shell
            .agents
            .get(agent_session_id)
            .map(|agent| agent.terminal.focus_handle(cx)),
        TabKind::Cli { .. } => shell
            .cli_tabs
            .get(&(key.clone(), id))
            .map(|cli| cli.terminal.focus_handle(cx)),
        _ => None,
    };
    div()
        .size_full()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                if this.state.worktree_mut(&target).active_tab != Some(id) {
                    this.state.worktree_mut(&target).activate_tab(id);
                    this.sync_inspector_flags(cx);
                    cx.notify();
                }
            }),
        )
        .when_some(terminal_focus, |d, focus| {
            d.on_mouse_down(MouseButton::Left, focus_on_press(focus))
        })
        .child(content)
        .into_any_element()
}
