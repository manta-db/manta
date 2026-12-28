//! Center pane: `ConnectionHub` when no connection is selected, connecting / SSH host-key /
//! error state while a selected connection has no active database, or the active layout's panes
//! as cards on the canvas (`Agent`, `Table`, `Schema`,
//! `NewTable`, `Query`, `Result`, `ErDiagram`, `Routine`, `CompareSync`, `ServerDashboard`).
//! Inactive layouts are not rendered; their views stay alive in the shell.
//!
//! The tab row (`tab_row`) sits above the center and the Right Dock in the shell's main column;
//! it is also the window's drag area and holds the window controls.
//!
//! An agent pane with an active approval docks the interactive approval sheet full-bleed
//! below its terminal; off-tab and external-MCP approvals surface in a floating toast and in
//! `RightDock` (`Approvals` tab).

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use gpui_kit::assets::IconName;
use manta_app::license::ProFeature;
use crate::views::pro_gate::pro_gate_panel;
use manta_app::ui::menu::{ContextMenuExt as _, DropdownMenuExt as _, Menu, MenuItem};
use gpui_kit::component::Icon;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode, ScrollbarPlacement};
use manta_app::agent_status::AgentState;
use gpui_kit::component::input::Input;
use gpui_kit::component::tooltip::Tooltip;
use manta_app::ui::components::{InputSize, MantaInputExt as _, logo_or, tooltip_sized};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::db_tree::{RowKind, TreeRow};
use manta_app::explorer::{LoadError, Loadable, conn_status};
use manta_app::state::{
    DropAnchor, DropTarget, LayoutId, LayoutTab, PaneDrop, RightDockTab, SplitAxis, SplitNode,
    SplitSide, TabId, TabKind, TabState, Wake, WorktreeState, is_docked_session, pane_drop_zone,
    select_offscreen_toast,
};
use manta_app::ui::brand::{IconRef, agent_icon};
use manta_app::ui::chrome::{
    TypeStyleExt, card_frame, empty_state, pane_header_frame, ui_rem,
};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{
    card, empty_view, engine_badge, env_dot, error_state, pill, focus_on_press, ghost_button, icon_button, tab_row_button,
    outline_button, popover_frame, primary_button,
};
use manta_app::ui::shortcuts::{effective_shortcut_label, shortcut_reference_entries};
use manta_app::ui::theme_runtime::{current_ui_prefs, mono_font, palette, with_alpha};
use manta_app::ui::tokens::{
    CARD_GAP, Palette, RADIUS_LG, TAB_FOOT, TAB_GAP, TAB_HEIGHT, TAB_MAX_WIDTH, TAB_MIN_WIDTH,
    TAB_PAD_X, TAB_ROW_HEIGHT, TypeRole,
};
use manta_app::ui::assets::{TAB_FOOT_LEFT_ASSET, TAB_FOOT_RIGHT_ASSET};
use manta_app::ui::window_chrome::ChromeLayout;
use manta_core::agent::AgentId;
use manta_core::approval::ApprovalState;
use manta_core::connection::{ConnectionConfig, WorktreeKey};

use super::{Shell, database_panel};
use super::explorer_pane::status_mark;
use crate::views::approval_drawer;
use crate::views::connection_hub;
use crate::views::import_status::{self, ImportToastActions};
use crate::views::plus_menu::{menu_item, plus_menu};
use crate::views::right_dock;
use crate::views::routine_view::routine_icon;
use crate::views::window_frame;

/// Docked approval sheet (expanded `ApprovalCard`, collapsed 1-line bar, or slim finished
/// feedback bar) anchored full-bleed under an agent terminal.
fn docked_approval_sheet(
    shell: &Shell,
    agent_session_id: &str,
    cx: &mut Context<Shell>,
) -> Option<AnyElement> {
    // Only render docked cards for sessions synced as docked in this frame so GPUI's single-paint
    // invariant holds even for asleep/stopped agent panes absent from `shell.agents`.
    if !is_docked_session(agent_session_id, &shell.docked_approval_sessions) {
        return None;
    }
    // Spans worktrees: a cross-connection approval is stored under its target worktree.
    let cards = shell.state.ordered_cards();
    if let Some((active, _, total)) = shell
        .approval_ui
        .active_for_session(agent_session_id, &cards)
    {
        if shell.approval_ui.is_collapsed(agent_session_id) {
            let env_tag = shell.connection_env_tag(&active.request.worktree.connection_id);
            let sid = agent_session_id.to_string();
            return Some(
                approval_drawer::collapsed_docked_bar(
                    active,
                    env_tag,
                    total,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_approval_sheet_collapse(sid.clone(), cx);
                    }),
                    cx,
                )
                .into_any_element(),
            );
        }
        let (card, _) = shell.cards.get(&active.request.id)?;
        return Some(card.clone().into_any_element());
    }
    if let Some((key, finished)) = shell.state.latest_finished_for_session(agent_session_id) {
        let on_dismiss = (finished.record.state == ApprovalState::Expired).then(|| {
            let target = key.clone();
            let id = finished.record.request.id.clone();
            Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.state.worktree_mut(&target).dismiss_card(&id);
                this.drop_stale_cards();
                cx.notify();
            })) as Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>
        });
        return Some(
            approval_drawer::finished_docked_bar(&finished.record, on_dismiss, cx)
                .into_any_element(),
        );
    }
    None
}

/// Global floating workspace toast for off-tab or external-MCP pending approvals, stacked above
/// `import_toast` when both are visible.
fn render_approval_toast(
    shell: &Shell,
    import_toast_visible: bool,
    cx: &mut Context<Shell>,
) -> Option<Stateful<Div>> {
    let ordered = shell.state.ordered_cards();
    let right_open = shell.right_dock.open && shell.right_dock.tab == RightDockTab::Approvals;
    let summary = select_offscreen_toast(
        &ordered,
        &shell.docked_approval_sessions,
        right_open,
        &shell.approval_ui,
        |conn_id| shell.connection_env_tag(conn_id),
    )?;
    let env_tag = shell.connection_env_tag(&summary.primary.request.worktree.connection_id);
    let bottom_offset_px = if import_toast_visible { 96. } else { 12. };
    let primary_id = summary.primary.request.id.clone();
    let all_ids = summary.all_ids.clone();
    Some(approval_drawer::offscreen_toast(
        &summary,
        env_tag,
        bottom_offset_px,
        cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.review_toast_approval(primary_id.clone(), window, cx);
        }),
        cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.dismiss_approval_toast(all_ids.clone(), cx);
        }),
        cx,
    ))
}

/// Top-left and top-right radii for a full-width banner sitting at the top edge of the center
/// surface. GPUI's `overflow_hidden` clips to a rectangle, so any tinted banner touching the
/// sheet's `.corner_lg()` corners must round its own matching corners.
fn top_banner_corners(
    first_tab_joins: bool,
    right_dock_open: bool,
    at_sheet_top: bool,
) -> (f32, f32) {
    if !at_sheet_top {
        return (0.0, 0.0);
    }
    let tl = if first_tab_joins { 0.0 } else { RADIUS_LG };
    let tr = if right_dock_open { 0.0 } else { RADIUS_LG };
    (tl, tr)
}

fn render_agent_error_banner(
    shell: &Shell,
    (left, right): (f32, f32),
    cx: &mut Context<Shell>,
) -> Option<Div> {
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
            .rounded_tl(px(left))
            .rounded_tr(px(right))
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
                icon_button("dismiss-agent-error", IconName::Close, tr("Dismiss"))
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.agent_error = None;
                        cx.notify();
                    })),
            ),
    )
}

/// Shown while a new CLI tab waits for Sentinel or a node of a cluster, which can take a while
/// during a failover.
fn render_finding_primary_banner(shell: &Shell, cx: &mut Context<Shell>) -> Option<Div> {
    let p = palette(cx);
    (shell.finding_primary > 0).then(|| {
        div()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(rgb(p.border))
            .type_role(TypeRole::Body)
            .text_color(rgb(p.muted))
            .child(tr("Looking for the server to connect to. The CLI opens when it is found…"))
    })
}

/// The connect-prompt banner shows while the prompt lives in the sidebar tree (see
/// `database_panel::prompt_in_panel`) but the tree cannot show it (`prompt_hidden_in_tree`);
/// it never opens anything.
fn connect_banner_shown(failed: bool, prompt_in_panel: bool, prompt_hidden: bool) -> bool {
    failed && prompt_in_panel && prompt_hidden
}

/// The sidebar is collapsed, or no row draws `conn_id`'s prompt (its connection row or
/// section is closed, or the filter dropped it).
fn prompt_hidden_in_tree(sidebar_collapsed: bool, rows: &[TreeRow], conn_id: &str) -> bool {
    sidebar_collapsed
        || !rows
            .iter()
            .any(|r| matches!(&r.kind, RowKind::ConnError { conn_id: c } if c == conn_id))
}

/// Points at a failed reconnect's prompt (host-key trust, retry) in the sidebar tree.
fn render_connect_banner(
    shell: &Shell,
    (left, right): (f32, f32),
    cx: &mut Context<Shell>,
) -> Option<Div> {
    let conn = shell
        .state
        .selected_connection()
        .and_then(|id| shell.connection(id))?;
    let err = match shell.databases.get(&conn.id) {
        Some(Loadable::Failed(err)) => err,
        _ => return None,
    };
    let owns_active = shell
        .state
        .active_worktree_key()
        .is_some_and(|k| k.connection_id == conn.id);
    let in_panel = database_panel::prompt_in_panel(shell.data_file_view.is_some(), owns_active);
    let hidden = prompt_hidden_in_tree(shell.ui_prefs.explorer_collapsed, &shell.tree_rows, &conn.id);
    if !connect_banner_shown(true, in_panel, hidden) {
        return None;
    }
    let text = match err {
        LoadError::HostKeyUnknown { .. } | LoadError::HostKeyMismatch { .. } => {
            tr("SSH host key needs review").to_string()
        }
        LoadError::Other(msg) => trf!("Connection error: {msg}", msg = msg),
    };
    let p = palette(cx);
    let reveal_id = conn.id.clone();
    Some(
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .rounded_tl(px(left))
            .rounded_tr(px(right))
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(with_alpha(p.danger, 0.08))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_role(TypeRole::Body)
                    .text_color(rgb(p.danger))
                    .child(text),
            )
            .child(
                div().flex_none().child(
                    ghost_button("connect-banner-review", tr("Review"), None)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.reveal_connection_in_tree(&reveal_id, cx);
                        })),
                ),
            ),
    )
}

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let first_tab_joins = first_tab_joins_surface(shell);
    let right_dock_open = shell.right_dock.open;
    let at_sheet_top = shell.services.bridge.is_ok();
    let error_corners = top_banner_corners(first_tab_joins, right_dock_open, at_sheet_top);
    let error_banner = render_agent_error_banner(shell, error_corners, cx);
    let connect_corners = top_banner_corners(
        first_tab_joins,
        right_dock_open,
        at_sheet_top && error_banner.is_none(),
    );
    let connect_banner = render_connect_banner(shell, connect_corners, cx);
    let pane = div()
        .size_full()
        .flex()
        .flex_col()
        .children(error_banner)
        .children(connect_banner)
        .children(render_finding_primary_banner(shell, cx));

    let (stage_content, peek, import_toast, import_strip) =
        if let Some((view, _)) = &shell.data_file_view {
            (view.clone().into_any_element(), None, None, None)
        } else if let Some(conn) = shell
            .state
            .selected_connection()
            .and_then(|id| shell.connection(id))
        {
            if let Some((key, worktree)) = shown_worktree(shell) {
                let layouts = worktree.layouts();
                let body = if !layouts.tabs().is_empty() && layouts.shown_tabs().is_empty() {
                    let n = layouts.settled_count();
                    empty_view(IconName::SquareCode, tr("No open tabs").to_string(), cx)
                        .child(
                            ghost_button(
                                "empty-settled",
                                if n == 1 {
                                    tr("1 settled tab").to_string()
                                } else {
                                    trf!("{n} settled tabs", n = n)
                                },
                                None,
                            )
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.set_settled_menu_open(true, cx)
                            })),
                        )
                        .into_any_element()
                } else if worktree.tabs.is_empty() {
                    empty_view(
                        IconName::SquareCode,
                        trf!("No open tabs in {conn} / {database}", conn = conn.name, database = key.database),
                        cx,
                    )
                    .child(
                        primary_button("empty-new-query", tr("New query"), Some(IconName::Plus))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_query(cx))),
                    )
                    .into_any_element()
                } else {
                    let layouts = worktree.layouts();
                    let active = layouts.active();
                    match active.zip(active.and_then(|id| layouts.visible_root(id))) {
                        Some((id, root)) => layout_tree(shell, key, worktree, id, root, &[], cx),
                        None => div().into_any_element(),
                    }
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
                            on_save_failed: Box::new(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    this.save_failed_import_artifact(save_key.clone(), window, cx);
                                },
                            )),
                            on_retry: Box::new(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    this.retry_failed_import(retry_key.clone(), window, cx);
                                },
                            )),
                            on_dismiss: Box::new(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    this.dismiss_import_toast(&dismiss_key, cx);
                                },
                            )),
                        },
                        cx,
                    )
                });
                (body, peek_overlay(shell, cx), import_toast, import_strip)
            } else {
                (
                    render_pending_connection(shell, conn, cx).into_any_element(),
                    None,
                    None,
                    None,
                )
            }
        } else {
            (
                connection_hub::render(shell, cx).into_any_element(),
                None,
                None,
                None,
            )
        };

    let approval_toast = render_approval_toast(shell, import_toast.is_some(), cx);

    pane.child(
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .child(div().flex_1().min_w_0().h_full().child(stage_content))
            .children(peek)
            .children(import_toast)
            .children(approval_toast),
    )
    .children(import_strip)
}

/// Spec Call 7: the peeked agent's terminal in a card over the stage. Not drawn while the
/// agent's own pane is, so its terminal entity is painted once.
fn peek_overlay(shell: &Shell, cx: &mut Context<Shell>) -> Option<Div> {
    let session = &shell.peek.as_ref()?.session;
    if shell.agent_pane_drawn(session) {
        return None;
    }
    let agent = shell.agents.get(session)?;
    let state = shell.agent_state(session)?;
    let p = palette(cx);
    let word = match state {
        AgentState::Working => tr("working"),
        AgentState::NeedsYou => tr("needs you"),
        AgentState::Done => tr("finished"),
        AgentState::Idle => tr("idle"),
        AgentState::Exited => tr("exited"),
    };
    let sheet = docked_approval_sheet(shell, session, cx);
    let body = match sheet {
        None => agent.render(cx).into_any_element(),
        Some(sheet) => div()
            .size_full()
            .flex()
            .flex_col()
            .child(div().flex_1().min_h_0().child(agent.render(cx)))
            .child(div().flex_none().child(sheet))
            .into_any_element(),
    };
    let header = div()
        .flex_none()
        .h(ui_rem(34.))
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(rgb(p.popover_border))
        .child(status_glyph(state, &p))
        .child(logo_or(agent_icon(&agent.id), 15., cx, |i| {
            i.size(ui_rem(15.)).text_color(rgb(p.muted))
        }))
        .child(
            div()
                .min_w_0()
                .truncate()
                .type_role(TypeRole::Body)
                .text_color(rgb(p.text))
                .child(shell.agent_title(session).unwrap_or_default()),
        )
        .child(
            div()
                .flex_none()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(word),
        )
        .child(div().flex_1())
        .child(
            ghost_button("peek-go-to", tr("↗ Go To"), None).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| this.peek_go_to(window, cx),
            )),
        )
        .child(
            icon_button("peek-close", IconName::Close, tr("Close")).on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| this.close_peek(window, cx),
            )),
        );
    Some(
        div()
            .absolute()
            .top(px(26.))
            .bottom(px(26.))
            .left(px(34.))
            .right(px(34.))
            .occlude()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(p.terminal_bg))
            .border_1()
            .border_color(rgb(p.popover_border))
            .corner_lg()
            .shadow_lg()
            .child(header.bg(rgb(p.popover)))
            .child(div().flex_1().min_h_0().child(body)),
    )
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
        .child(status_mark(
            &p,
            conn_status(shell.databases.get(&conn.id)),
            SharedString::from(format!("center-status-{}", conn.id)),
        ));

    let hub_btn = |id: &'static str| {
        ghost_button(id, tr("Connection Hub"), Some(IconName::Server))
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
                    .child(tr("Connecting and resolving databases…")),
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
                                .child(trf!("First connection to SSH host {host}:{port}", host = host, port = port)),
                        )
                        .child(div().type_role(TypeRole::Secondary).text_color(rgb(p.muted)).child(
                            tr("Its host key is not known yet. Verify that this fingerprint matches the server before trusting it:"),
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
                                    ghost_button("center-cancel-host-key", tr("Cancel"), None)
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.cancel_host_key(id_cancel.clone(), cx);
                                        })),
                                )
                                .child(
                                    primary_button(
                                        "center-trust-host-key",
                                        tr("Trust and connect"),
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
                                .child(trf!("SSH host key changed for {host}:{port}", host = host, port = port)),
                        )
                        .child(div().type_role(TypeRole::Secondary).text_color(rgb(p.muted)).child(
                            tr("The server's host key does not match the one on record. Verify the fingerprint with your administrator before retrying."),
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
                                        tr("Retry"),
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
                                        tr("Edit Connection…"),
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
                                        tr("Retry"),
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
                trf!("No databases found in {conn}", conn = conn.name),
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
                            tr("Reconnect"),
                            Some(IconName::RefreshCw),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.reconnect(id_retry.clone(), cx);
                        })),
                    ),
            )
            .into_any_element()
        }
        Some(Loadable::Ready(_)) => {
            let reveal_id = conn_id.clone();
            empty_view(
                IconName::Database,
                tr("Select a database in the sidebar"),
                cx,
            )
            .when(shell.ui_prefs.explorer_collapsed, |d| {
                d.child(
                    ghost_button(
                        "center-show-databases",
                        tr("Show Databases"),
                        Some(IconName::PanelLeftOpen),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.reveal_connection_in_tree(&reveal_id, cx);
                    })),
                )
            })
            .into_any_element()
        }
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
            .unwrap_or_else(|| tab.shown_title()),
        TabKind::Cli { .. } => shell
            .cli_tabs
            .get(&(key.clone(), tab.id))
            .map(crate::views::agent_tab::CliTab::label)
            .unwrap_or_else(|| tab.shown_title()),
        _ => tab.shown_title(),
    }
}

fn tab_icon(shell: &Shell, tab: &TabState) -> IconRef {
    let icon = match &tab.kind {
        TabKind::Agent { agent_session_id } => match shell.agents.get(agent_session_id) {
            Some(a) => return agent_icon(&a.id),
            None => IconName::Terminal,
        },
        TabKind::Cli { .. } => IconName::Terminal,
        TabKind::Table { .. } => IconName::Table,
        TabKind::Document { .. } => IconName::Braces,
        TabKind::KeyValue { .. } => IconName::Key,
        TabKind::Schema { .. } | TabKind::NewTable { .. } => IconName::TableProperties,
        TabKind::Query { .. } => IconName::SquareCode,
        TabKind::Result { .. } => IconName::Rows3,
        TabKind::ErDiagram { .. } => IconName::Network,
        TabKind::Routine { routine } => routine_icon(routine.kind),
        TabKind::CompareSync => IconName::GitCompare,
        TabKind::ServerDashboard => IconName::Server,
    };
    icon.into()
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

/// An agent status glyph: a 12px `accent` spinner while Working, a `!` badge when it needs you,
/// a 7px `success` dot when Done, an 8px `muted` ring when Idle and the hollow 9px `muted` ring
/// once it exited.
pub(super) fn status_glyph(state: AgentState, p: &Palette) -> Div {
    let ring = |size: f32, width: f32| {
        div()
            .flex_none()
            .size(px(size))
            .rounded_full()
            .border(px(width))
            .border_color(rgb(p.muted))
    };
    match state {
        // A scene-level rotation: unlike `Spinner` (`with_animation`), it re-renders no view
        // per frame. Static under reduced motion.
        AgentState::Working => div().flex_none().child(
            svg()
                .path(IconName::Loader.path())
                .size(px(12.))
                .text_color(rgb(p.accent))
                .with_timed_transformation(TimedTransformation::rotation(
                    std::time::Duration::from_millis(900),
                    Transformation::default(),
                )),
        ),
        AgentState::NeedsYou => div()
            .flex_none()
            .size(ui_rem(14.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(with_alpha(p.warning, 0.15))
            .type_role(TypeRole::Micro)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.warning))
            .child("!"),
        AgentState::Done => div()
            .flex_none()
            .size(px(7.))
            .rounded_full()
            .bg(rgb(p.success)),
        AgentState::Idle => ring(8., 1.5),
        AgentState::Exited => ring(9., 1.),
    }
}

/// An agent pane header's status: the glyph, or a `Needs you` pill, named in a tooltip.
/// `None` for other panes.
fn pane_status(shell: &Shell, tab: &TabState, p: &Palette) -> Option<Stateful<Div>> {
    let TabKind::Agent { agent_session_id } = &tab.kind else {
        return None;
    };
    let state = shell.agent_state(agent_session_id)?;
    let tip = match state {
        AgentState::Working => tr("Working"),
        AgentState::NeedsYou => tr("Needs you"),
        AgentState::Done => tr("Finished"),
        AgentState::Idle => tr("Idle"),
        AgentState::Exited => tr("Exited"),
    };
    let mark = match state {
        AgentState::NeedsYou => pill(tr("Needs you"), None, p.warning, with_alpha(p.warning, 0.15)),
        state => status_glyph(state, p),
    };
    Some(
        mark.flex_none()
            .id(SharedString::from(format!("pane-status-{}", tab.id.0)))
            .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tip)).build(window, cx)),
    )
}

/// Spec Call 5: a tab's status is its most urgent agent's.
fn layout_status(shell: &Shell, worktree: &WorktreeState, id: LayoutId) -> Option<AgentState> {
    worktree
        .layouts()
        .panes(id)
        .into_iter()
        .filter_map(|pane| worktree.tabs.iter().find(|t| t.id == pane))
        .filter_map(|t| match &t.kind {
            TabKind::Agent { agent_session_id } => shell.agent_state(agent_session_id),
            _ => None,
        })
        .max_by_key(|s| s.rank())
}

/// Table, Schema, and New Table tabs with uncommitted schema edits get an `accent` dirty dot.
pub(crate) fn schema_dirty(shell: &Shell, key: &WorktreeKey, tab: &TabState, cx: &App) -> bool {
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

/// The tab row's "+" menu, centred on the bottom `TAB_HEIGHT` band shared by the tabs and header.
fn plus_slot(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    div()
        .flex()
        .flex_none()
        .self_end()
        .h(ui_rem(TAB_HEIGHT))
        .items_center()
        .child(plus_menu(shell, &shell.plus_menu, cx))
}

/// The dashed "N settled" chip after the "+", and the menu it opens listing each settled tab
/// (icon, title, status glyph). `None` while nothing is settled.
fn settled_chip(
    shell: &Shell,
    key: &WorktreeKey,
    worktree: &WorktreeState,
    cx: &mut Context<Shell>,
) -> Option<Popover> {
    let layouts = worktree.layouts();
    let n = layouts.settled_count();
    if n == 0 {
        return None;
    }
    let p = palette(cx);
    let weak = cx.entity().downgrade();
    let rows: Vec<AnyElement> = layouts
        .tabs()
        .iter()
        .filter(|l| l.settled.is_some())
        .map(|layout| {
            let lead = worktree
                .layout_lead(layout.id)
                .and_then(|id| worktree.tabs.iter().find(|t| t.id == id));
            let title = match (&layout.name, lead) {
                (Some(name), _) => name.clone(),
                (None, Some(tab)) => tab_label(shell, key, tab),
                (None, None) => String::new(),
            };
            let icon = lead.map_or(IconName::Terminal.into(), |t| tab_icon(shell, t));
            let (open_key, id) = (key.clone(), layout.id);
            menu_item(format!("settled-{}", id.0), icon, &title, cx)
                .children(layout_status(shell, worktree, id).map(|s| status_glyph(s, &p)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_settled_layout(&open_key, id, window, cx)
                }))
                .into_any_element()
        })
        .collect();
    let open = shell.settled_menu_open;
    Some(
        Popover::new("settled-menu")
            .anchor(Anchor::TopLeft)
            .open(open)
            .on_open_change(move |open, _, cx| {
                weak.update(cx, |shell, cx| shell.set_settled_menu_open(*open, cx))
                    .ok();
            })
            .trigger(
                ghost_button("settled-chip", trf!("{n} settled", n = n), None)
                    .border_1()
                    .border_dashed()
                    .border_color(rgb(p.border))
                    .selected(open),
            )
            .map(|pop| popover_frame(pop, cx))
            .child(
                div()
                    .w(ui_rem(260.))
                    .flex()
                    .flex_col()
                    .children(rows),
            ),
    )
}

/// The worktree whose layouts the center shows: none while a data file is open, on the hub, or
/// while the selected connection has no active database.
/// The first tab is active and sits on the content surface's left edge, so the surface's
/// top-left corner stays square to join it.
pub fn first_tab_joins_surface(shell: &Shell) -> bool {
    !shell.ui_prefs.explorer_collapsed
        && shown_worktree(shell).is_some_and(|(_, worktree)| {
            let layouts = worktree.layouts();
            layouts.shown_tabs().first().copied() == layouts.active()
                && layouts.active().is_some()
        })
}

pub(super) fn shown_worktree(shell: &Shell) -> Option<(&WorktreeKey, &WorktreeState)> {
    if shell.data_file_view.is_some() {
        return None;
    }
    let conn = shell
        .state
        .selected_connection()
        .and_then(|id| shell.connection(id))?;
    let key = shell
        .state
        .active_worktree_key()
        .filter(|k| k.connection_id == conn.id)?;
    Some((key, shell.state.active_worktree()?))
}

/// The top row of the main column, in every state: with the sidebar hidden its toggle and search
/// lead; then one pill per layout and the "+" menu while a worktree is shown; then the free space,
/// which drags the window and takes tab/object drops as a new layout; then the panel toggles and
/// the window controls. No background: it sits on the main column's canvas.
pub fn tab_row(
    shell: &Shell,
    chrome: ChromeLayout,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> Div {
    let sidebar_hidden = shell.ui_prefs.explorer_collapsed;
    let shown = shown_worktree(shell);
    let leading = sidebar_hidden.then(|| {
        div()
            .flex()
            .flex_none()
            .self_end()
            .h(ui_rem(TAB_HEIGHT))
            .items_center()
            .gap_1()
            .child(
                tab_row_button(
                    "tab-row-sidebar-toggle",
                    IconName::PanelLeftOpen,
                    tr("Show Sidebar (Ctrl+B)"),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_explorer(cx))),
            )
            .child(
                tab_row_button("tab-row-search", IconName::Search, tr("Search (Ctrl+K)")).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_palette(None, window, cx)
                    }),
                ),
            )
    });
    // While tabs overflow they share the list's last measured width evenly, so a whole number of
    // them fills it: no tab is cut at either edge and "‹" / "›" step exactly one tab.
    let rem = window.rem_size();
    let tab_slot = shown
        .and_then(|(_, worktree)| {
            manta_app::tab_wheel::overflow_slot_width(
                f32::from(shell.tab_list_width.get()),
                worktree.layouts().shown_tabs().len(),
                f32::from(ui_rem(TAB_MIN_WIDTH).to_pixels(rem)),
                f32::from(ui_rem(TAB_GAP).to_pixels(rem)),
            )
        })
        .map(px);
    // The slots scroll horizontally inside their own container, so many layouts never push the
    // "+", the toggles and the window controls past the right edge; the active one stays in view.
    let items = shown.map_or_else(Vec::new, |(key, worktree)| {
        let layouts = worktree.layouts();
        let shown_ids = layouts.shown_tabs();
        // Only on a change: a re-render must not undo the user's own scrolling.
        // Keyed by worktree too: layout ids restart in each worktree.
        // A tab being renamed grows to fit its input: keep that one in view while it lasts.
        let renaming = shell.rename_layout.as_ref().filter(|r| r.key == *key).map(|r| r.id);
        let focus = renaming.or(layouts.active());
        let seen = focus.map(|f| (key.clone(), f, shown_ids.len(), renaming.is_some()));
        if let Some(ix) = shown_ids.iter().position(|id| Some(*id) == focus)
            && shell.tab_scrolled_for.replace(seen.clone()) != seen
        {
            shell.tab_scroll.scroll_to_item(ix);
            shell.tab_align.snap.set(true);
        }
        shown_ids
            .iter()
            .filter_map(|id| layouts.get(*id))
            .map(|layout| layout_tab_item(shell, key, worktree, layout, tab_slot, cx))
            .collect()
    });
    // Zero-cost resize probe, the list's last child so slot indices stay put: on a width change
    // it re-arms the scroll and repaints so the active tab stays visible.
    let active_ix = shown.and_then(|(_, worktree)| {
        let layouts = worktree.layouts();
        layouts
            .shown_tabs()
            .iter()
            .position(|id| Some(*id) == layouts.active())
    });
    let tab_count = shown.map_or(0, |(_, worktree)| worktree.layouts().shown_tabs().len());
    let (width, handle, align, view) = (
        shell.tab_list_width.clone(),
        shell.tab_scroll.clone(),
        shell.tab_align.clone(),
        cx.entity_id(),
    );
    let on_resize = canvas(
        move |bounds, _, cx| {
            // The list applied this frame's scroll before painting this last child.
            let mut repaint = align.snap.take() && snap_tabs_to_left_edge(&handle, tab_count);
            if width.replace(bounds.size.width) != bounds.size.width {
                if let Some(ix) = active_ix {
                    handle.scroll_to_item(ix);
                    align.snap.set(true);
                }
                repaint = true;
            }
            if repaint {
                cx.notify(view);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full();
    let tab_list = div()
        .id("tab-row-scroll")
        .flex()
        .items_end()
        .gap(ui_rem(TAB_GAP))
        .w_full()
        .h_full()
        .min_w_0()
        .overflow_x_scroll()
        // A vertical wheel steps tabs (`Shell::wheel_tabs`); only horizontal deltas scroll the list.
        .restrict_scroll_to_axis()
        .track_scroll(&shell.tab_scroll)
        .children(items)
        .child(on_resize);
    // Once tabs are at TAB_MIN_WIDTH the row scrolls: a chevron lists the tabs out of view.
    let overflow = shown
        .filter(|_| shell.tab_scroll.max_offset().x > px(0.))
        .map(|(key, worktree)| {
            let layouts = worktree.layouts();
            let entries: Vec<(LayoutId, String)> = layouts
                .shown_tabs()
                .iter()
                .filter_map(|id| layouts.get(*id))
                .map(|layout| (layout.id, layout_label(shell, key, worktree, layout)))
                .collect();
            let (handle, this, key) = (shell.tab_scroll.clone(), cx.entity().downgrade(), key.clone());
            // Same band and button as the "+" (see `plus_slot`), so the two line up.
            div().flex().flex_none().self_end().h(ui_rem(TAB_HEIGHT)).items_center().child(
                tab_row_button("tab-row-overflow", IconName::ChevronDown, tr("Hidden tabs"))
                    .dropdown_menu(move |mut menu, _, _| {
                        // Read at open time: the user may have scrolled since the last render.
                        let (width, dx) = (handle.bounds().size.width, handle.offset().x);
                        for (ix, (id, label)) in entries.iter().enumerate() {
                            let hidden = tab_span(&handle, ix).is_some_and(|(left, right)| {
                                left + dx < -px(1.) || right + dx > width + px(1.)
                            });
                            if !hidden {
                                continue;
                            }
                            let (this, key, id) = (this.clone(), key.clone(), *id);
                            menu = menu.item(MenuItem::new(label.clone()).on_click(
                                move |_, window, cx| {
                                    this.update(cx, |this, cx| {
                                        this.activate_layout(&key, id, window, cx)
                                    })
                                    .ok();
                                },
                            ));
                        }
                        menu
                    }),
            )
        });
    // Orca-style "‹" / "›" around the list while it overflows: each click scrolls one tab.
    let overflowing = shell.tab_scroll.max_offset().x > px(0.);
    let p = palette(cx);
    let track_hover_bg: Hsla = with_alpha(p.border, 0.35).into();
    // Draggable horizontal scrollbar along the bottom edge of the tab list while overflowing.
    let tab_list_wrap = div()
        .relative()
        .flex()
        .h_full()
        .min_w_0()
        .child(tab_list)
        .when(overflowing, |d| {
            d.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(7.))
                    .child(
                        Scrollbar::horizontal(&shell.tab_scroll)
                            .id("tab-row-h-scrollbar")
                            .placement(ScrollbarPlacement::BottomLeft)
                            .mode(ScrollbarMode::Always)
                            .viewport_from_layout()
                            .styles(move |s| {
                                s.track(|t| t.width(px(7.)))
                                    .track_hover(|t| t.bg(track_hover_bg).width(px(7.)))
                                    .track_active(|t| t.bg(track_hover_bg).width(px(7.)))
                                    .thumb(|t| t.width(px(3.)).inset(px(1.5)).radius(px(1.5)))
                                    .thumb_hover(|t| {
                                        t.width(px(5.)).inset(px(1.)).radius(px(2.5))
                                    })
                                    .thumb_active(|t| {
                                        t.width(px(5.)).inset(px(1.)).radius(px(2.5))
                                    })
                            }),
                    ),
            )
        });
    let step_button = |id: &'static str, icon: IconName, tip: &'static str, step: i32, at_end: bool| {
        let handle = shell.tab_scroll.clone();
        div().flex().flex_none().self_end().h(ui_rem(TAB_HEIGHT)).items_center().child(
            tab_row_button(id, icon, tip)
                .disabled(at_end)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    if scroll_tabs_by_one(&handle, tab_count, step) {
                        cx.notify();
                    }
                })),
        )
    };
    let offset_x = shell.tab_scroll.offset().x;
    let scroll_left = (shown.is_some() && overflowing).then(|| {
        step_button("tab-row-left", IconName::ChevronLeft, tr("Scroll tabs left"), -1, offset_x >= px(0.))
    });
    let scroll_right = (shown.is_some() && overflowing).then(|| {
        let at_end = last_tab_visible(&shell.tab_scroll, tab_count);
        step_button("tab-row-right", IconName::ChevronRight, tr("Scroll tabs right"), 1, at_end)
    });
    let plus = shown.map(|_| plus_slot(shell, cx));
    let settled_chip = shown
        .and_then(|(key, worktree)| settled_chip(shell, key, worktree, cx))
        .map(|chip| {
            div()
                .flex()
                .flex_none()
                .self_end()
                .h(ui_rem(TAB_HEIGHT))
                .items_center()
                .child(chip)
        });
    let mut spacer = window_frame::drag_region("tab-row-drag", window, cx)
        .flex_1()
        // The window stays draggable from the row however many layouts are open.
        .min_w(ui_rem(32.))
        .h_full();
    if let Some((key, worktree)) = shown {
        let (slot_key, len) = (key.clone(), worktree.layouts().tabs().len());
        spacer = spacer
            .on_drag_move(cx.listener(
                move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                    if !e.bounds.contains(&e.event.position) {
                        this.leave_drop_target(|t| matches!(t, DropTarget::NewLayout(_)), cx);
                        return;
                    }
                    let dragged = e.drag(cx);
                    if dragged.key != slot_key {
                        return;
                    }
                    let tab = dragged.tab;
                    this.set_drop_target(&slot_key, tab, Some(DropTarget::NewLayout(len)), cx);
                },
            ))
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                this.drop_tab(dragged, DropAnchor::TabRow, window, cx);
            }))
            .on_drop(cx.listener(move |this, dragged: &DraggedObject, window, cx| {
                this.drop_object(dragged, DropAnchor::TabRow, window, cx);
            }));
    }
    let traffic_inset = window_frame::needs_traffic_light_inset(window);
    div()
        .h(ui_rem(TAB_ROW_HEIGHT))
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .map(|d| {
            // The macOS traffic lights sit at the row's left while the sidebar is hidden
            // outside fullscreen.
            if !sidebar_hidden {
                // The first tab lines up with the content surface's left edge.
                d
            } else if traffic_inset {
                d.pl(px(window_frame::TRAFFIC_LIGHTS_WIDTH))
            } else {
                d.pl(ui_rem(11.))
            }
        })
        .when(!chrome.show_controls, |d| d.pr(ui_rem(12.)))
        .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
            this.wheel_tabs(e, window, cx);
        }))
        .children(leading)
        .children(scroll_left)
        .child(tab_list_wrap)
        .children(scroll_right)
        .children(overflow)
        .children(plus)
        .children(settled_chip)
        .child(spacer)
        .child(right_dock::panel_toggles(shell, cx))
        .when(chrome.show_controls, |d| {
            d.child(window_frame::window_controls(chrome, window, cx))
        })
}

/// Tab `ix`'s left and right, measured from the first tab's left. The list's own position may
/// lag a frame behind (e.g. as "‹" appears), but these distances do not.
fn tab_span(handle: &ScrollHandle, ix: usize) -> Option<(Pixels, Pixels)> {
    let first = handle.bounds_for_item(0)?.left();
    let b = handle.bounds_for_item(ix)?;
    Some((b.left() - first, b.right() - first))
}

/// Scrolls the tab list so tab `ix` starts at its left edge, as far as the list scrolls.
/// Returns whether the offset changed.
fn align_tab_left(handle: &ScrollHandle, ix: usize) -> bool {
    let Some((left, _)) = tab_span(handle, ix) else {
        return false;
    };
    let offset = handle.offset();
    let x = (-left).clamp(-handle.max_offset().x, px(0.));
    if x == offset.x {
        return false;
    }
    handle.set_offset(point(x, offset.y));
    true
}

/// When a tab is cut by the list's left edge, scrolls on so the next tab starts at that edge
/// (the active tab, kept in view on the right, only moves left).
fn snap_tabs_to_left_edge(handle: &ScrollHandle, tab_count: usize) -> bool {
    let dx = handle.offset().x;
    let cut = (0..tab_count.saturating_sub(1)).find(|ix| {
        tab_span(handle, *ix).is_some_and(|(left, right)| left + dx < -px(1.) && right + dx > px(1.))
    });
    cut.is_some_and(|ix| align_tab_left(handle, ix + 1))
}

/// Whether the last tab is entirely in view (nothing more to scroll to on the right).
fn last_tab_visible(handle: &ScrollHandle, tab_count: usize) -> bool {
    let (width, dx) = (handle.bounds().size.width, handle.offset().x);
    tab_count
        .checked_sub(1)
        .and_then(|ix| tab_span(handle, ix))
        .is_none_or(|(_, right)| right + dx <= width + px(1.))
}

/// "‹" / "›": puts the tab before / after the first fully visible one at the left edge.
fn scroll_tabs_by_one(handle: &ScrollHandle, tab_count: usize, step: i32) -> bool {
    if step > 0 && last_tab_visible(handle, tab_count) {
        return false;
    }
    let dx = handle.offset().x;
    let Some(first) = (0..tab_count)
        .find(|ix| tab_span(handle, *ix).is_some_and(|(left, _)| left + dx >= -px(1.)))
    else {
        return false;
    };
    let target = (first as i32 + step).clamp(0, tab_count.saturating_sub(1) as i32) as usize;
    align_tab_left(handle, target)
}

/// A layout tab's title: its own name, else its lead pane's label; ` Z` while zoomed.
fn layout_label(shell: &Shell, key: &WorktreeKey, worktree: &WorktreeState, layout: &LayoutTab) -> String {
    let label = match &layout.name {
        Some(name) => name.clone(),
        None => layout_auto_title(shell, key, worktree, layout.id),
    };
    if layout.zoomed.is_some() {
        format!("{label} Z")
    } else {
        label
    }
}

/// The title a layout shows without a name of its own: its lead pane's.
pub(crate) fn layout_auto_title(
    shell: &Shell,
    key: &WorktreeKey,
    worktree: &WorktreeState,
    id: LayoutId,
) -> String {
    worktree
        .layout_lead(id)
        .and_then(|id| worktree.tabs.iter().find(|t| t.id == id))
        .map(|tab| tab_label(shell, key, tab))
        .unwrap_or_default()
}

/// A layout's pill in the tab row, named by its lead pane (icon, title, running dot). The
/// active layout is filled; `✕` shows on it and on hover and closes every pane of the layout.
fn layout_tab_item(
    shell: &Shell,
    key: &WorktreeKey,
    worktree: &WorktreeState,
    layout: &LayoutTab,
    slot: Option<Pixels>,
    cx: &mut Context<Shell>,
) -> Div {
    let p = palette(cx);
    let active = worktree.layouts().active() == Some(layout.id);
    // The first shown tab sits on the surface's left edge: no left foot there.
    let left_foot = !(active && first_tab_joins_surface(shell));
    let lead = worktree
        .layout_lead(layout.id)
        .and_then(|id| worktree.tabs.iter().find(|t| t.id == id));
    let name = SharedString::from(format!("layout-tab-{}", layout.id.0));
    let (activate_key, close_key, id) = (key.clone(), key.clone(), layout.id);
    let index = worktree
        .layouts()
        .tabs()
        .iter()
        .position(|l| l.id == id)
        .unwrap_or_default();
    let (move_key, reorder_key) = (key.clone(), key.clone());
    let hovered = cx.has_active_drag()
        && shell.tab_drag.as_ref().and_then(|d| d.target) == Some(DropTarget::Layout(id));
    let payload = DraggedLayout {
        key: key.clone(),
        layout: id,
        title: lead.map_or_else(SharedString::default, |t| tab_label(shell, key, t).into()),
    };
    let rename_input = shell
        .rename_layout
        .as_ref()
        .filter(|r| r.id == id && r.key == *key)
        .map(|r| r.input.clone());
    let renaming = rename_input.is_some();
    let label = layout_label(shell, key, worktree, layout);
    let has_others = worktree.layouts().shown_tabs().len() > 1;
    let menu = layout_tab_menu(cx.entity().downgrade(), key.clone(), id, has_others);
    let tab = div()
        .id(name.clone())
        .group(name.clone())
        .flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap(ui_rem(7.))
        .h(ui_rem(TAB_HEIGHT))
        .px(ui_rem(TAB_PAD_X))
        .corner_tab_top()
        .cursor_pointer()
        .type_role(TypeRole::Control)
        // The active tab wears the content surface's colour, like herdr.
        .when(active, |d| {
            d.bg(rgb(p.panel))
                .text_color(rgb(p.text))
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |d| {
            d.text_color(rgb(p.muted)).hover(|s| s.bg(rgb(p.hover)))
        })
        .when(hovered, |d| d.border_2().border_color(rgb(p.accent)))
        .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
            this.activate_layout(&activate_key, id, window, cx);
            if e.click_count() >= 2 {
                this.start_rename_layout(activate_key.clone(), id, window, cx);
            }
        }))
        // Dragging would fight text selection in the rename input.
        .when(rename_input.is_none(), |d| {
            d.on_drag(payload, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
        })
        .on_drag_move(
            cx.listener(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                if !e.bounds.contains(&e.event.position) {
                    this.leave_drop_target(|t| *t == DropTarget::Layout(id), cx);
                    return;
                }
                let dragged = e.drag(cx);
                if dragged.key != move_key {
                    return;
                }
                let tab = dragged.tab;
                this.set_drop_target(&move_key, tab, Some(DropTarget::Layout(id)), cx);
            }),
        )
        .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
            this.drop_tab(dragged, DropAnchor::TabRow, window, cx);
        }))
        .on_drop(cx.listener(move |this, dragged: &DraggedObject, window, cx| {
            this.drop_object_on_layout(dragged, id, window, cx);
        }))
        .on_drop(cx.listener(move |this, dragged: &DraggedLayout, _, cx| {
            if dragged.key == reorder_key {
                this.drop_layout(dragged, index, cx);
            }
        }))
        .when_some(lead, |d, tab| {
            d.child(
                div()
                    .flex_none()
                    .when(!active, |d| d.opacity(0.6))
                    .child(logo_or(tab_icon(shell, tab), 14., cx, |i| i.size(ui_rem(14.)))),
            )
                .child(match &rename_input {
                    Some(input) => div()
                        .flex_none()
                        .w(ui_rem(140.))
                        // Clicks in the input must not reach the tab and restart the rename.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(Input::new(input).manta_input(InputSize::Regular))
                        .into_any_element(),
                    None => div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(label)
                        .into_any_element(),
                })
                .when(
                    matches!(tab.kind, TabKind::Cli { .. }) && agent_running(shell, key, tab),
                    |d| {
                        d.child(
                            div()
                                .flex_none()
                                .size(ui_rem(6.))
                                .rounded_full()
                                .bg(rgb(p.success)),
                        )
                    },
                )
                // Idle is the quiet default: tabs leave it out.
                .children(
                    layout_status(shell, worktree, id)
                        .filter(|s| *s != AgentState::Idle)
                        .map(|s| status_glyph(s, &p)),
                )
        })
        .when(worktree.agent_overflow_count(id) > 0, |d| {
            d.child(
                div()
                    .flex_none()
                    .h(ui_rem(22.))
                    .px(ui_rem(7.))
                    .flex()
                    .items_center()
                    .rounded_full()
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .child(format!("+{}", worktree.agent_overflow_count(id))),
            )
        })
        .child(
            div()
                .flex_none()
                .when(!active, |d| {
                    d.opacity(0.).group_hover(name.clone(), |s| s.opacity(1.))
                })
                .child(
                    icon_button(
                        SharedString::from(format!("close-layout-{}", id.0)),
                        IconName::Close,
                        tr("Close tab"),
                    )
                    .size(ButtonSize::IconSm)
                    .icon_size(12.)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.request_close_layout(&close_key, id, window, cx);
                    })),
                ),
        );
    // Browser-style: the slot reaches the row's bottom edge, where the content surface starts,
    // so the active tab (sheet colour) and its two concave feet join it.
    let foot = |asset: &'static str| {
        svg()
            .path(asset)
            .absolute()
            .bottom_0()
            .size(ui_rem(TAB_FOOT))
            .text_color(rgb(p.panel))
    };
    div()
        .relative()
        .flex()
        // Overflowing: an even slot (see `overflow_slot_width`). Otherwise every tab shares
        // the same target width (`TAB_MAX_WIDTH`) and shrinks evenly down to `TAB_MIN_WIDTH`.
        // A tab being renamed keeps its natural width so the input stays usable.
        .map(|d| match slot.filter(|_| !renaming) {
            Some(w) => d.flex_none().w(w),
            None if renaming => d.flex_shrink_0().min_w(ui_rem(TAB_MIN_WIDTH)),
            None => d
                .w(ui_rem(TAB_MAX_WIDTH))
                .flex_shrink(1.)
                .min_w(ui_rem(TAB_MIN_WIDTH)),
        })
        .self_end()
        .h(ui_rem(TAB_HEIGHT))
        .when(active, |d| {
            d.pr(ui_rem(TAB_FOOT))
                .when(left_foot, |d| d.pl(ui_rem(TAB_FOOT)))
                .when(left_foot, |d| d.child(foot(TAB_FOOT_LEFT_ASSET).left_0()))
                .child(foot(TAB_FOOT_RIGHT_ASSET).right_0())
        })
        .child(tab.context_menu(menu))
}

/// The tab's right-click menu.
fn layout_tab_menu(
    shell: WeakEntity<Shell>,
    key: WorktreeKey,
    id: LayoutId,
    has_others: bool,
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
    move |menu, _, _| {
        let (rename, new, settle, others, close) = (
            shell.clone(),
            shell.clone(),
            shell.clone(),
            shell.clone(),
            shell.clone(),
        );
        let (rename_key, settle_key, others_key, close_key) =
            (key.clone(), key.clone(), key.clone(), key.clone());
        menu.item(
            MenuItem::new(tr("Rename"))
                .icon(IconName::Pencil)
                .on_click(move |_, window, cx| {
                    rename
                        .update(cx, |this, cx| {
                            this.start_rename_layout(rename_key.clone(), id, window, cx)
                        })
                        .ok();
                }),
        )
        .item(
            MenuItem::new(tr("New Tab"))
                .icon(IconName::Plus)
                .on_click(move |_, window, cx| {
                    new.update(cx, |this, cx| this.set_plus_menu_open(true, window, cx))
                        .ok();
                }),
        )
        .item(MenuItem::new(tr("Settle")).on_click(move |_, window, cx| {
            settle
                .update(cx, |this, cx| this.settle_layout(&settle_key, id, window, cx))
                .ok();
        }))
        .separator()
        .item(
            MenuItem::new(tr("Close Other Tabs"))
                .disabled(!has_others)
                .on_click(move |_, window, cx| {
                    others
                        .update(cx, |this, cx| {
                            this.close_other_layouts(&others_key, id, window, cx)
                        })
                        .ok();
                }),
        )
        .item(MenuItem::new(tr("Close")).icon(IconName::Close).on_click(
            move |_, window, cx| {
                close
                    .update(cx, |this, cx| {
                        this.request_close_layout(&close_key, id, window, cx)
                    })
                    .ok();
            },
        ))
    }
}

/// A pane being dragged: what the drop needs, plus the ghost's icon and title.
#[derive(Clone)]
pub(crate) struct DraggedTab {
    pub key: WorktreeKey,
    pub tab: TabId,
    pub icon: IconRef,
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
            .child(logo_or(self.icon, 11.5, cx, |i| i.size_3p5()))
            .child(self.title.clone())
    }
}

/// A tab-row tab being dragged to a new place in the row.
#[derive(Clone)]
pub(crate) struct DraggedLayout {
    pub key: WorktreeKey,
    pub layout: LayoutId,
    pub title: SharedString,
}

/// The ghost that follows the pointer: the tab's title on `selected` with `popover_border`.
impl Render for DraggedLayout {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .flex()
            .items_center()
            .h(ui_rem(28.))
            .px_3()
            .corner_md()
            .bg(rgb(p.selected))
            .border_1()
            .border_color(rgb(p.popover_border))
            .shadow_lg()
            .type_role(TypeRole::Body)
            .text_color(rgb(p.text))
            .child(self.title.clone())
    }
}

/// A table being dragged from the sidebar tree.
#[derive(Clone)]
pub(crate) struct DraggedObject {
    pub key: WorktreeKey,
    pub object: String,
    pub icon: IconName,
}

/// The ghost that follows the pointer: icon + object name on `selected` with `popover_border`.
impl Render for DraggedObject {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .h(ui_rem(28.))
            .px_3()
            .corner_md()
            .bg(rgb(p.selected))
            .border_1()
            .border_color(rgb(p.popover_border))
            .shadow_lg()
            .type_role(TypeRole::Body)
            .text_color(rgb(p.text))
            .child(Icon::new(self.icon).size_3p5())
            .child(self.object.clone())
    }
}

/// The pane being dragged and its current drop target.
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

/// The pane header's context menu: Move to New Tab and Close Others are disabled when the
/// pane is alone in its layout.
fn pane_menu(
    shell: WeakEntity<Shell>,
    key: WorktreeKey,
    pane: TabId,
    has_others: bool,
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
    move |menu, _, _| {
        let (move_shell, move_key) = (shell.clone(), key.clone());
        let (close_shell, close_key) = (shell.clone(), key.clone());
        let (others_shell, others_key) = (shell.clone(), key.clone());
        menu.item(
            MenuItem::new(tr("Move to New Tab"))
                .disabled(!has_others)
                .on_click(move |_, window, cx| {
                    move_shell
                        .update(cx, |shell, cx| {
                            shell.move_to_new_tab(&move_key, pane, window, cx)
                        })
                        .ok();
                }),
        )
        .separator()
        .item(MenuItem::new(tr("Close")).icon(IconName::Close).on_click(
            move |_, window, cx| {
                close_shell
                    .update(cx, |shell, cx| {
                        shell.request_close_tab(&close_key, pane, window, cx)
                    })
                    .ok();
            },
        ))
        .item(
            MenuItem::new(tr("Close Others"))
                .disabled(!has_others)
                .on_click(move |_, _, cx| {
                    others_shell
                        .update(cx, |shell, cx| shell.close_others(&others_key, pane, cx))
                        .ok();
                }),
        )
    }
}

/// A pane's `content` as a drop target: tracks the zone under the pointer and shows its
/// preview while a pane is dragged over it. The preview is the last child, so it paints over
/// the content (grids and terminals have opaque backgrounds).
fn pane_drop_area(
    shell: &Shell,
    key: &WorktreeKey,
    pane: TabId,
    content: AnyElement,
    cx: &mut Context<Shell>,
) -> Div {
    let target = shell
        .tab_drag
        .as_ref()
        .and_then(|d| d.target)
        .or(shell.object_drop);
    let zone = match target {
        Some(DropTarget::Pane(p, zone)) if cx.has_active_drag() && p == pane => Some(zone),
        _ => None,
    };
    let (key, object_key) = (key.clone(), key.clone());
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .on_drag_move(
            cx.listener(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                if !e.bounds.contains(&e.event.position) {
                    this.leave_drop_target(
                        |t| matches!(t, DropTarget::Pane(p, _) if *p == pane),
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
                this.set_drop_target(&key, tab, Some(DropTarget::Pane(pane, zone)), cx);
            }),
        )
        .on_drag_move(
            cx.listener(move |this, e: &DragMoveEvent<DraggedObject>, _, cx| {
                if !e.bounds.contains(&e.event.position) {
                    this.leave_object_drop(
                        |t| matches!(t, DropTarget::Pane(p, _) if *p == pane),
                        cx,
                    );
                    return;
                }
                if e.drag(cx).key != object_key {
                    return;
                }
                let at = e.event.position - e.bounds.origin;
                let zone = pane_drop_zone(
                    f32::from(at.x),
                    f32::from(at.y),
                    f32::from(e.bounds.size.width),
                    f32::from(e.bounds.size.height),
                );
                this.set_object_drop(&object_key, Some(DropTarget::Pane(pane, zone)), cx);
            }),
        )
        .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
            this.drop_tab(dragged, DropAnchor::Pane(pane), window, cx);
        }))
        .on_drop(cx.listener(move |this, dragged: &DraggedObject, window, cx| {
            this.drop_object(dragged, DropAnchor::Pane(pane), window, cx);
        }))
        .child(content)
        .when_some(zone, |d, zone| d.child(drop_overlay(zone, cx)))
}

/// Renders the split tree of `layout`; `Horizontal` lays children out side by side, with a
/// `CARD_GAP` divider between cards.
fn layout_tree(
    shell: &Shell,
    key: &WorktreeKey,
    worktree: &WorktreeState,
    layout: LayoutId,
    node: &SplitNode,
    path: &[usize],
    cx: &mut Context<Shell>,
) -> AnyElement {
    match node {
        SplitNode::Leaf(id) => pane_card(shell, key, worktree, *id, cx),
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
                        .child(layout_tree(
                            shell,
                            key,
                            worktree,
                            layout,
                            child,
                            &child_path,
                            cx,
                        ))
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
                            .set_divider(layout, &own_path, index, at)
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

/// The `CARD_GAP` between two panes: a hit area around a hairline that turns into a 2px
/// `accent` line while hovered; dragging it resizes the panes on both sides.
fn divider(path: &[usize], index: usize, horizontal: bool, cx: &mut Context<Shell>) -> Stateful<Div> {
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
        .when(horizontal, |d| {
            d.w(px(1.)).h_full().group_hover(id.clone(), |s| s.w(px(2.)).bg(rgb(p.accent)))
        })
        .when(!horizontal, |d| {
            d.h(px(1.)).w_full().group_hover(id.clone(), |s| s.h(px(2.)).bg(rgb(p.accent)))
        });
    div()
        .id(id.clone())
        .group(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .when(horizontal, |d| {
            d.w(px(CARD_GAP))
                .h_full()
                .cursor(CursorStyle::ResizeLeftRight)
        })
        .when(!horizontal, |d| {
            d.h(px(CARD_GAP))
                .w_full()
                .cursor(CursorStyle::ResizeUpDown)
        })
        .on_drag(payload, |drag, _, _, cx| cx.new(|_| drag.clone()))
        .child(line)
}

/// Group name the header's hover buttons key on.
const PANE_HEADER_GROUP: &str = "pane-header";

/// One of the header's hover buttons; the tooltip appends the chord for `shortcut` from `labels`.
fn hover_button(
    name: &str,
    icon: IconName,
    action: &'static str,
    shortcut: &str,
    pane: TabId,
    labels: &[(&'static str, String)],
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let tip = match labels.iter().find(|(id, _)| *id == shortcut) {
        Some((_, keys)) => format!("{action} ({keys})"),
        None => action.to_string(),
    };
    icon_button(SharedString::from(format!("{name}-pane-{}", pane.0)), icon, action)
        .tooltip(tip)
        .size(ButtonSize::IconSm)
        .on_click(on_click)
}

/// A pane's one-line header: icon, bold title, a dirty dot for unsaved schema edits, `conn/db`
/// for terminals, then the view's controls, an agent's status glyph and `✕`. Dragging it moves the pane;
/// right-click opens Close / Close Others.
fn pane_header(
    shell: &Shell,
    key: &WorktreeKey,
    tab: &TabState,
    cx: &mut Context<Shell>,
) -> impl IntoElement {
    let p = palette(cx);
    let id = tab.id;
    let focused = shell
        .state
        .worktree(key)
        .is_some_and(|wt| wt.active_tab() == Some(id));
    // A table, query, result or new-table header carries its toolbar controls; its view entity builds them so the
    // handlers target it. The view is an uncached child of `Shell`, so its notifies dirty `Shell` too.
    let table = matches!(tab.kind, TabKind::Table { .. } | TabKind::Schema { .. })
        .then(|| shell.tables.get(&(key.clone(), tab.id)).map(|(view, _)| view.clone()))
        .flatten();
    let place = if matches!(tab.kind, TabKind::Agent { .. } | TabKind::Cli { .. }) {
        let conn = shell
            .connection(&key.connection_id)
            .map_or(key.connection_id.as_str(), |c| c.name.as_str());
        Some(format!("{conn}/{}", key.database))
    } else if matches!(tab.kind, TabKind::Document { .. }) {
        shell
            .documents
            .get(&(key.clone(), tab.id))
            .and_then(|(view, _)| view.read(cx).header_subtitle())
    } else {
        table.as_ref().and_then(|view| view.read(cx).header_subtitle())
    };
    // Agent and CLI views are uncached children of `Shell` too, so their notifies repaint it.
    let controls = match &tab.kind {
        TabKind::Agent { agent_session_id } => shell
            .agents
            .get(agent_session_id)
            .map(|a| a.header_controls(cx).into_any_element()),
        TabKind::Cli { .. } => shell
            .cli_tabs
            .get(&(key.clone(), id))
            .map(|c| c.header_controls(cx).into_any_element()),
        TabKind::Document { .. } => shell
            .documents
            .get(&(key.clone(), id))
            .map(|(view, _)| view.update(cx, |v, cx| v.header_controls(cx))),
        TabKind::NewTable { .. } => shell
            .new_tables
            .get(&(key.clone(), id))
            .map(|(view, _)| view.update(cx, |v, cx| v.header_controls(cx))),
        TabKind::Query { .. } => shell
            .queries
            .get(&(key.clone(), id))
            .map(|(view, _)| view.update(cx, |v, cx| v.header_controls(cx))),
        TabKind::Result { .. } => shell
            .results
            .get(&(key.clone(), id))
            .and_then(|(view, _)| view.update(cx, |v, cx| v.header_controls(cx))),
        TabKind::ErDiagram { .. } => shell
            .er_diagrams
            .get(&(key.clone(), id))
            .map(|(view, _)| view.update(cx, |v, cx| v.header_controls(cx))),
        TabKind::Routine { .. } => shell
            .routine_views
            .get(&(key.clone(), id))
            .map(|view| view.update(cx, |v, cx| v.header_controls(cx))),
        TabKind::CompareSync => shell
            .compare_syncs
            .get(&(key.clone(), id))
            .map(|(view, _)| view.update(cx, |v, cx| v.header_controls(cx))),
        TabKind::ServerDashboard => shell
            .server_dashboards
            .get(&(key.clone(), id))
            .map(|(view, _)| view.update(cx, |v, cx| v.header_controls(cx))),
        _ => table.map(|view| view.update(cx, |t, cx| t.header_controls(cx))),
    };
    let payload = DraggedTab {
        key: key.clone(),
        tab: id,
        icon: tab_icon(shell, tab),
        title: tab_label(shell, key, tab).into(),
    };
    let close_key = key.clone();
    let has_others = shell
        .state
        .worktree(key)
        .is_some_and(|wt| !wt.other_tabs(id).is_empty());
    let zoomed = shell
        .state
        .worktree(key)
        .is_some_and(|wt| {
            let l = wt.layouts();
            l.layout_of(id).and_then(|lid| l.get(lid)).is_some_and(|l| l.zoomed == Some(id))
        });
    let overrides = current_ui_prefs(cx).shortcut_overrides;
    let labels = shortcut_reference_entries()
        .into_iter()
        .map(|e| (e.id, effective_shortcut_label(&e, &overrides)))
        .collect::<Vec<_>>();
    pane_header_frame()
        .id(SharedString::from(format!("pane-header-{}", id.0)))
        .group(PANE_HEADER_GROUP)
        .child(
            div()
                .flex_none()
                .when(!focused, |d| d.opacity(0.6))
                .child(logo_or(tab_icon(shell, tab), 14., cx, |i| i.size(ui_rem(14.)))),
        )
        .child(
            div()
                .min_w_0()
                .max_w(ui_rem(260.))
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .when(focused, |d| d.text_color(rgb(p.text)))
                .when(!focused, |d| d.text_color(rgb(p.muted)))
                .child(tab_label(shell, key, tab)),
        )
        .when(schema_dirty(shell, key, tab, cx), |d| {
            d.child(
                div()
                    .flex_none()
                    .size(ui_rem(6.))
                    .rounded_full()
                    .bg(rgb(p.accent)),
            )
        })
        .when_some(place, |d, place| {
            d.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(p.muted))
                    .child(place),
            )
        })
        .when(matches!(tab.kind, TabKind::Agent { .. } | TabKind::Cli { .. }), |d| {
            d.child(env_dot(shell.connection_env_tag(&key.connection_id), cx).flex_none())
        })
        .child(div().flex_1())
        .child(
            div()
                .min_w_0()
                .flex()
                .justify_end()
                .overflow_hidden()
                .children(controls),
        )
        .children(pane_status(shell, tab, &p))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                // Visibility, not display: a hover that flips display between
                // prepaint and paint paints unprepainted buttons and panics.
                .invisible()
                .group_hover(PANE_HEADER_GROUP, |s| s.visible())
                .child(hover_button(
                    "split-right",
                    IconName::PanelRight,
                    tr("Split Right"),
                    "split_right",
                    id,
                    &labels,
                    cx.listener({
                        let key = key.clone();
                        move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.activate_tab(&key, id, window, cx);
                            this.split_with_plus_menu(Some(SplitSide::Right), window, cx);
                        }
                    }),
                ))
                .child(hover_button(
                    "split-down",
                    IconName::PanelBottom,
                    tr("Split Down"),
                    "split_down",
                    id,
                    &labels,
                    cx.listener({
                        let key = key.clone();
                        move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.activate_tab(&key, id, window, cx);
                            this.split_with_plus_menu(Some(SplitSide::Down), window, cx);
                        }
                    }),
                ))
                .child(hover_button(
                    "zoom",
                    if zoomed { IconName::Minimize } else { IconName::Maximize },
                    if zoomed { tr("Unzoom") } else { tr("Zoom") },
                    "zoom_pane",
                    id,
                    &labels,
                    cx.listener({
                        let key = key.clone();
                        move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.activate_tab(&key, id, window, cx);
                            this.state.worktree_mut(&key).toggle_zoom(id);
                            cx.notify();
                        }
                    }),
                ))
                .child(hover_button(
                    "close",
                    IconName::Close,
                    tr("Close"),
                    "close_pane",
                    id,
                    &labels,
                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.activate_tab(&close_key, id, window, cx);
                        this.request_close_tab(&close_key, id, window, cx);
                    }),
                )),
        )
        .on_drag(payload, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
        .context_menu(pane_menu(cx.entity().downgrade(), key.clone(), id, has_others))
}

/// How far a card's view sits in from the card's left, right and bottom edges: GPUI clips to
/// rectangles only, so a view's square corner must fall inside the card's rounded corner.
pub(crate) const CARD_CONTENT_INSET: f32 = RADIUS_LG * (1.0 - std::f32::consts::FRAC_1_SQRT_2);

/// A restored tab that did not start: why, and Retry.
fn wake_failed_view(text: String, key: &WorktreeKey, id: TabId, cx: &mut Context<Shell>) -> Div {
    let key = key.clone();
    let retry = cx.listener(move |this, _: &ClickEvent, _, cx| this.retry_wake(&key, id, cx));
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(error_state(
            text,
            SharedString::from(format!("retry-wake-{}", id.0)),
            retry,
            cx,
        ))
}

/// A pane as a card: its header over its view, with the accent border while focused.
fn pane_card(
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
                None => match shell.asleep.get(&(key.clone(), id)) {
                    Some(Wake::Agent(rec)) => {
                        let name = match &rec.agent {
                            AgentId::BuiltIn(b) => b.display_name().to_string(),
                            AgentId::CustomProfile(p) => shell
                                .ui_prefs
                                .ai_agents
                                .custom_profile(p)
                                .map_or_else(|| tr("Custom").into(), |p| p.name.clone()),
                            AgentId::AdHocCustom => tr("Custom").into(),
                        };
                        match shell.wake_failed.get(&(key.clone(), id)) {
                            Some(err) => wake_failed_view(
                                trf!("Couldn't resume {name}: {err}", name = name, err = err),
                                key,
                                id,
                                cx,
                            ),
                            None => empty_view(IconName::Bot, trf!("Resuming {name}…", name = name), cx),
                        }
                    }
                    _ => empty_view(IconName::Bot, tr("This agent is no longer running"), cx),
                }
                .into_any_element(),
            };
            match docked_approval_sheet(shell, agent_session_id, cx) {
                None => agent,
                Some(sheet) => div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().flex_1().min_h_0().child(agent))
                    .child(div().flex_none().child(sheet))
                    .into_any_element(),
            }
        }
        TabKind::Table { .. } | TabKind::Schema { .. } => {
            match shell.tables.get(&(key.clone(), id)) {
                Some((view, _)) => view.clone().into_any_element(),
                None => empty_state(&p, tr("Loading…")).into_any_element(),
            }
        }
        TabKind::Document { .. } => match shell.documents.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, tr("Loading…")).into_any_element(),
        },
        TabKind::KeyValue { .. } => match shell.keyvalues.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, tr("Loading…")).into_any_element(),
        },
        TabKind::NewTable { .. } => match shell.new_tables.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, tr("Loading…")).into_any_element(),
        },
        TabKind::Query { .. } => match shell.queries.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, tr("Loading…")).into_any_element(),
        },
        TabKind::Result { .. } => match shell.results.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, tr("Loading…")).into_any_element(),
        },
        TabKind::ErDiagram { .. } => match shell.er_diagrams.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, tr("Loading…")).into_any_element(),
        },
        TabKind::Routine { .. } => match shell.routine_views.get(&(key.clone(), id)) {
            Some(view) => view.clone().into_any_element(),
            None => empty_state(&p, tr("Loading…")).into_any_element(),
        },
        TabKind::CompareSync => match shell.compare_syncs.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None if !manta_app::license::is_pro(cx) => {
                pro_gate_panel(ProFeature::CompareSync, None, cx).into_any_element()
            }
            None => empty_state(&p, tr("Loading…")).into_any_element(),
        },
        TabKind::ServerDashboard => match shell.server_dashboards.get(&(key.clone(), id)) {
            Some((view, _)) => view.clone().into_any_element(),
            None => empty_state(&p, tr("Loading…")).into_any_element(),
        },
        TabKind::Cli { label } => match shell.cli_tabs.get(&(key.clone(), id)) {
            Some(cli) => cli.render(cx).into_any_element(),
            None if shell.asleep.contains_key(&(key.clone(), id)) => {
                match shell.wake_failed.get(&(key.clone(), id)) {
                    Some(err) => {
                        wake_failed_view(trf!("Couldn't start {label}: {err}", label = label, err = err), key, id, cx)
                    }
                    None => empty_view(IconName::Terminal, trf!("Starting {label}…", label = label), cx),
                }
                .into_any_element()
            }
            None => empty_view(IconName::Terminal, tr("CLI session ended"), cx).into_any_element(),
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
    // Only a split marks its focused pane; a lone pane needs no marker. Transparent border
    // elsewhere keeps the content from shifting when focus moves.
    let focused = worktree.active_tab() == Some(id) && worktree.shown_tabs().len() > 1;
    card_frame(&p)
        .size_full()
        .border_1()
        .border_color(if focused { rgb(p.accent).into() } else { gpui::transparent_black() })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                if this.state.worktree_mut(&target).active_tab() != Some(id) {
                    this.state.worktree_mut(&target).activate_tab(id);
                    this.sync_inspector_flags(cx);
                    cx.notify();
                }
            }),
        )
        .when_some(terminal_focus, |d, focus| {
            d.on_mouse_down(MouseButton::Left, focus_on_press(focus))
        })
        .child(pane_header(shell, key, tab, cx))
        .child(
            pane_drop_area(
                shell,
                key,
                id,
                div().size_full().child(content).into_any_element(),
                cx,
            )
            .px(px(CARD_CONTENT_INSET))
            .pb(px(CARD_CONTENT_INSET)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{
        RADIUS_LG, RowKind, TreeRow, connect_banner_shown, prompt_hidden_in_tree,
        top_banner_corners,
    };

    #[test]
    fn top_banner_rounds_only_sheet_corners_it_touches() {
        assert_eq!(top_banner_corners(false, false, true), (RADIUS_LG, RADIUS_LG));
        assert_eq!(top_banner_corners(true, false, true), (0.0, RADIUS_LG));
        assert_eq!(top_banner_corners(false, true, true), (RADIUS_LG, 0.0));
        assert_eq!(top_banner_corners(true, true, true), (0.0, 0.0));
        assert_eq!(top_banner_corners(false, false, false), (0.0, 0.0));
    }

    #[test]
    fn connect_banner_shows_only_when_the_tree_prompt_is_hidden() {
        assert!(connect_banner_shown(true, true, true));
        assert!(!connect_banner_shown(true, true, false));
        assert!(!connect_banner_shown(true, false, true));
        assert!(!connect_banner_shown(false, true, true));
    }

    #[test]
    fn tree_prompt_is_hidden_when_collapsed_or_without_its_error_row() {
        let err = |id: &str| TreeRow {
            id: format!("x|{id}|note"),
            depth: 1,
            kind: RowKind::ConnError { conn_id: id.into() },
            open: None,
            focusable: false,
        };
        assert!(prompt_hidden_in_tree(true, &[err("c1")], "c1"));
        assert!(!prompt_hidden_in_tree(false, &[err("c1")], "c1"));
        assert!(prompt_hidden_in_tree(false, &[], "c1"));
        assert!(prompt_hidden_in_tree(false, &[err("c2")], "c1"));
    }
}
