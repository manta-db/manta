//! Left sidebar: a `42px` header (logo, search, toggle), the Connections list where each
//! connection expands to its databases, the Agents list (all connections, grouped by status,
//! split from Connections by a draggable divider), and a footer with Settings, Help, the MCP button and
//! `+ New Connection`. Connect progress, host-key prompts and errors render in the center.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_org::{GroupBy, SectionKind, build_sections};
use manta_app::explorer::{LoadError, Loadable};
use manta_app::sidebar::{AgentGroup, AgentRow, elapsed_label, group_agents};
use manta_app::state::now_ms;
use manta_app::ui::assets::APP_LOGO_ASSET;
use manta_app::ui::brand::agent_icon;
use manta_app::ui::chrome::{
    CornerExt as _, TypeStyleExt, empty_state, pane_footer_frame, ui_rem,
};
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, composite, empty_view, error_state, ghost_button, icon_button, kbd,
    primary_button,
};
use manta_app::ui::shortcuts::SHORTCUTS_SHORTCUT_LABEL;
use manta_app::ui::theme_runtime::{palette, ui_scale_factor};
use manta_app::ui::tokens::{Palette, SIDEBAR_HEADER_HEIGHT, TypeRole, canvas_color};
use manta_core::connection::{AccessMode, ConnectionConfig, WorktreeKey};

use super::Shell;
use super::workspace_pane::agent_status_glyph;
use super::explorer_pane::{
    DraggedConnection, DraggedGroup, approval_badge, connection_view_menu, database_error,
    group_edit_row, list_drop_tail, render_header_menu, render_section,
};
use crate::views::connection_import_dialog::ImportTab;
use crate::views::plus_menu::menu_item;
use crate::views::window_frame;

const HELP_MENU_WIDTH: f32 = 234.;

const SETTINGS_TOOLTIP: &str = if cfg!(target_os = "macos") {
    "Settings (Cmd+,)"
} else {
    "Settings (Ctrl+,)"
};

const SEARCH_HINT: &str = if cfg!(target_os = "macos") { "⌘K" } else { "Ctrl K" };

/// Fill for sidebar inputs: a touch lighter than the canvas the sidebar shares.
fn field_fill(p: &Palette) -> u32 {
    composite(p.text, 0.06, canvas_color(p))
}

const DOCS_URL: &str = "https://github.com/manta-db/manta#readme";
const CHANGELOG_URL: &str = "https://github.com/manta-db/manta/releases";
const ISSUES_URL: &str = "https://github.com/manta-db/manta/issues";
const GITHUB_URL: &str = "https://github.com/manta-db/manta";

pub(super) fn render(shell: &Shell, window: &mut Window, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let scale = ui_scale_factor(cx);
    let top_left = px(window_frame::chrome(window).corners.top_left);
    div()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(rgb(canvas_color(&p)))
        // The sidebar touches the window's top-left corner, so it rounds its own corner.
        .rounded_tl(top_left)
        .child(header(&p, top_left, window, cx))
        .child(
            div().flex_1().min_h_0().child(
                v_resizable("sidebar-split")
                    .child(
                        resizable_panel()
                            .size(px(300. * scale))
                            .size_range(px(120. * scale)..px(1200. * scale))
                            .child(connections(shell, &p, cx)),
                    )
                    .child(
                        resizable_panel()
                            .size(px(200. * scale))
                            .size_range(px(90. * scale)..px(1200. * scale))
                            .child(agents(shell, &p, cx)),
                    ),
            ),
        )
        .child(footer(shell, &p, cx))
}

/// The header doubles as the window's drag area; on macOS the traffic lights sit at its left.
fn header(
    p: &Palette,
    top_left: Pixels,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    window_frame::drag_region("sidebar-header", window, cx)
        .h(ui_rem(SIDEBAR_HEADER_HEIGHT))
        .flex_none()
        .map(|d| {
            if cfg!(target_os = "macos") {
                d.pl(px(window_frame::TRAFFIC_LIGHTS_WIDTH))
            } else {
                d.pl_3()
            }
        })
        .pr_2()
        .rounded_tl(top_left)
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .id("sidebar-search")
                .flex_1()
                .min_w_0()
                .h(ui_rem(28.))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .corner_md()
                .bg(rgb(field_fill(p)))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(composite(p.text, 0.10, canvas_color(p)))))
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                // A press here must not start a window move.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.open_palette(None, window, cx)
                }))
                .child(img(APP_LOGO_ASSET).size(px(14.)).flex_none())
                .child(div().flex_1().min_w_0().truncate().child("Search or run"))
                .child(div().flex_none().child(SEARCH_HINT)),
        )
        .child(
            icon_button(
                "sidebar-toggle",
                IconName::PanelLeftClose,
                "Hide Sidebar (Ctrl+B)",
            )
            .xsmall()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_explorer(cx))),
        )
}

/// The Connections section: its header, the search input, and the list.
fn connections(shell: &Shell, p: &Palette, cx: &mut Context<Shell>) -> Div {
    let filter = shell.connection_filter(cx);
    let has_connections = matches!(&shell.connections, Loadable::Ready(list) if !list.is_empty());

    let body = match &shell.connections {
        Loadable::Loading => empty_state(p, "Loading connections…").into_any_element(),
        Loadable::Failed(err) => error_state(
            format!("Could not read connections: {err}"),
            "retry-connections",
            cx.listener(|this, _: &ClickEvent, _, cx| this.reload_connections(cx)),
            cx,
        )
        .into_any_element(),
        Loadable::Ready(list)
            if list.is_empty()
                && shell.connection_groups.is_empty()
                && shell.group_edit.is_none() =>
        {
            empty_view(IconName::Database, "No connections yet", cx)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1p5()
                        .child(
                            primary_button(
                                "empty-new-connection",
                                "New connection",
                                Some(IconName::Plus),
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| this.open_form(window, cx),
                            )),
                        )
                        .child(
                            ghost_button(
                                "empty-import-connections",
                                "Import / Detect…",
                                Some(IconName::Import),
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.open_import_connections_dialog(
                                        ImportTab::Client,
                                        window,
                                        cx,
                                    )
                                },
                            )),
                        )
                        .child(
                            ghost_button(
                                "empty-open-data-file",
                                "Open Data File…",
                                Some(IconName::File),
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.open_data_file_picker(window, cx);
                                },
                            )),
                        )
                        .child(
                            ghost_button(
                                "empty-manta-bundle",
                                "Team / .manta…",
                                Some(IconName::Folder),
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.open_manta_bundle_dialog(window, cx);
                                },
                            )),
                        ),
                )
                .into_any_element()
        }
        Loadable::Ready(list) => {
            let sections = build_sections(list, &shell.section_view(true), &filter);
            if sections.is_empty() {
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .px_3()
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child("No matching connections"),
                    )
                    .child(
                        ghost_button("clear-conn-filters", "Clear filters", None)
                            .xsmall()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.clear_connection_filters(window, cx)
                            })),
                    )
                    .into_any_element()
            } else {
                let ungrouped_header = sections
                    .iter()
                    .any(|s| s.kind == SectionKind::Ungrouped && s.show_header);
                let drop_tail = cx.has_active_drag() && shell.can_drop_into_groups(cx);
                div()
                    .id("connection-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .pb_2()
                    .on_drop(cx.listener(|this, dragged: &DraggedConnection, _, cx| {
                        this.drop_connection(dragged, cx);
                    }))
                    .on_drop(cx.listener(|this, dragged: &DraggedGroup, _, cx| {
                        this.drop_group(dragged, cx);
                    }))
                    .children({
                        // The new-group row goes after the last group section.
                        let new_row_at = sections
                            .iter()
                            .rposition(|s| matches!(s.kind, SectionKind::Group(_)))
                            .map_or(sections.len(), |i| i + 1);
                        let mut rows: Vec<AnyElement> = sections
                            .into_iter()
                            .map(|sec| {
                                render_section(shell, p, "conn", true, sec, &filter, cx)
                                    .into_any_element()
                            })
                            .collect();
                        if shell
                            .group_edit
                            .as_ref()
                            .is_some_and(|e| e.target.is_none())
                        {
                            rows.insert(new_row_at, group_edit_row(shell, p).into_any_element());
                        }
                        rows
                    })
                    .when(drop_tail, |d| {
                        d.child(list_drop_tail(shell, p, ungrouped_header, cx))
                    })
                    .into_any_element()
            }
        }
    };

    let query_non_empty = !filter.query.trim().is_empty();
    let view_prefs = shell.ui_prefs.connection_view;
    let view_this = cx.entity().downgrade();
    let active_tag = shell.conn_filter_tag.clone();
    let can_new_group = view_prefs.group_by == GroupBy::Group && !filter.is_active();

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .gap_0p5()
                .pl(px(14.))
                .pr_2()
                .pt_1p5()
                .pb_1()
                .child(
                    div()
                        .type_role(TypeRole::GroupLabel)
                        .text_color(rgb(p.muted))
                        .child("Connections"),
                )
                .child(div().flex_1())
                .child(
                    icon_button(
                        "conn-view-options",
                        IconName::Ellipsis,
                        "Connection options",
                    )
                    .xsmall()
                    .selected(view_prefs.favorites_only)
                    .dropdown_menu(move |menu, window, cx| {
                        let (group_this, import_this) = (view_this.clone(), view_this.clone());
                        connection_view_menu(menu, &view_this, view_prefs, window, cx)
                            .separator()
                            .item(
                                PopupMenuItem::new("New group")
                                    .icon(IconName::Folder)
                                    .disabled(!can_new_group)
                                    .on_click(move |_, window, cx| {
                                        group_this
                                            .update(cx, |this, cx| {
                                                this.start_group_edit(None, window, cx)
                                            })
                                            .ok();
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Import / Detect…")
                                    .icon(IconName::Import)
                                    .on_click(move |_, window, cx| {
                                        import_this
                                            .update(cx, |this, cx| {
                                                this.open_import_connections_dialog(
                                                    ImportTab::Client,
                                                    window,
                                                    cx,
                                                )
                                            })
                                            .ok();
                                    }),
                            )
                    }),
                )
                .child(
                    icon_button("new-connection", IconName::Plus, "New connection")
                        .xsmall()
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_form(window, cx)
                        })),
                ),
        )
        .when(has_connections, |d| {
            d.child(
                div()
                    .px_2()
                    .pb_1p5()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(ui_rem(28.))
                                    .corner_md()
                                    .bg(rgb(field_fill(p)))
                                    .child(
                                        Input::new(&shell.conn_filter)
                                            .xsmall()
                                            .appearance(false),
                                    ),
                            )
                            .when(query_non_empty, |d| {
                                d.child(
                                    icon_button(
                                        "clear-conn-search",
                                        IconName::Close,
                                        "Clear search",
                                    )
                                    .xsmall()
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, window, cx| {
                                            this.conn_filter
                                                .update(cx, |s, cx| s.set_value("", window, cx));
                                            cx.notify();
                                        },
                                    )),
                                )
                            }),
                    )
                    .when_some(active_tag, |d, tag| {
                        d.child(
                            div().flex().items_center().child(
                                div()
                                    .id("active-tag-filter-pill")
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py(px(1.))
                                    .corner_sm()
                                    .bg(rgb(composite(p.accent, ACCESS_PILL_ALPHA, canvas_color(p))))
                                    .text_color(rgb(p.accent))
                                    .type_role(TypeRole::Micro)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.conn_filter_tag = None;
                                        cx.notify();
                                    }))
                                    .child(Icon::new(IconName::Tag).size(px(10.)))
                                    .child(div().max_w(px(120.)).truncate().child(tag))
                                    .child(Icon::new(IconName::Close).size(px(10.))),
                            ),
                        )
                    }),
            )
        })
        .when_some(shell.delete_error.clone(), |d, err| {
            d.child(
                div()
                    .pl(px(14.))
                    .pr_2()
                    .pb_1()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(err),
            )
        })
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
}

/// The Agents section: a count header, then agents grouped Needs approval / Running / Exited.
fn agents(shell: &Shell, p: &Palette, cx: &mut Context<Shell>) -> Div {
    let rows = shell.agent_rows();
    let total = rows.len();
    let active = shell
        .state
        .active_worktree_key()
        .zip(shell.state.active_worktree().and_then(|wt| wt.active_tab()));
    let now = now_ms();
    let mut list = div().flex().flex_col().pb_2();
    for (group, rows) in group_agents(rows) {
        let colour = match group {
            AgentGroup::NeedsApproval => p.danger,
            AgentGroup::Running => p.warning,
            AgentGroup::Exited => p.muted,
        };
        list = list.child(
            div()
                .pl(px(14.))
                .pt_1()
                .type_role(TypeRole::GroupLabel)
                .text_color(rgb(colour))
                .child(group.label()),
        );
        for row in rows {
            let selected = shell.agents.get(&row.session_id).is_some_and(|a| {
                active.is_some_and(|(key, tab)| key == &a.worktree && tab == a.tab)
            });
            list = list.child(agent_row(shell, p, row, group, selected, now, cx));
        }
    }
    div()
        .size_full()
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(rgb(p.border))
        .child(
            div()
                .flex_none()
                .pl(px(14.))
                .pr_2()
                .pt_1p5()
                .pb_1()
                .type_role(TypeRole::GroupLabel)
                .text_color(rgb(p.muted))
                .child(format!("Agents {total}")),
        )
        .child(if total == 0 {
            div()
                .px_3()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child("No agents running")
                .into_any_element()
        } else {
            list.id("agent-list").flex_1().overflow_y_scroll().into_any_element()
        })
}

fn agent_row(
    shell: &Shell,
    p: &Palette,
    row: AgentRow,
    group: AgentGroup,
    selected: bool,
    now: u64,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let agent = shell.agents.get(&row.session_id);
    let glyph = agent.and_then(|a| {
        let tab = shell
            .state
            .worktree(&a.worktree)?
            .tabs
            .iter()
            .find(|t| t.id == a.tab)?;
        agent_status_glyph(shell, &a.worktree, tab, p)
    });
    let session_id = row.session_id.clone();
    div()
        .id(format!("agent-{}", row.session_id))
        .h(px(30.))
        .mx_1()
        .px_2()
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .corner_md()
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.focus_agent(&session_id, window, cx)
        }))
        .children(agent.map(|a| {
            Icon::new(agent_icon(&a.id))
                .size(px(14.))
                .text_color(rgb(p.muted))
        }))
        .child(
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.text))
                .flex_none()
                .max_w(px(110.))
                .truncate()
                .child(row.title),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .type_role(TypeRole::Micro)
                .text_color(rgb(p.muted))
                .child(row.connection_name),
        )
        .child(if group == AgentGroup::NeedsApproval {
            approval_badge(p, row.pending)
        } else {
            div()
                .flex_none()
                .type_role(TypeRole::Micro)
                .text_color(rgb(p.muted))
                .child(elapsed_label(now, row.started_at_ms))
        })
        .children(glyph)
}

/// The database rows under an expanded connection, or its connect state.
pub(super) fn database_rows(
    shell: &Shell,
    p: &Palette,
    prefix: &str,
    conn: &ConnectionConfig,
    cx: &Context<Shell>,
) -> Option<Div> {
    let rows = div()
        .flex()
        .flex_col()
        .ml(px(22.))
        .mr(px(6.))
        .mb(px(2.))
        .pl_1()
        .border_l_1()
        .border_color(rgb(p.border));
    let status = |color: u32| {
        div()
            .px_2()
            .py(px(3.))
            .flex()
            .items_center()
            .gap_1p5()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(color))
    };
    let state = shell.databases.get(&conn.id)?;
    // With a database open the center shows its tabs, not the connect prompt, so the prompt
    // (host-key trust, retry) shows here.
    let owns_active = shell
        .state
        .active_worktree_key()
        .is_some_and(|k| k.connection_id == conn.id);
    let (rows_shown, prompt_shown) = shown_parts(
        shell.sidebar_expanded.contains(&conn.id),
        matches!(state, Loadable::Failed(_)),
        owns_active,
    );
    if !rows_shown {
        return match state {
            Loadable::Failed(err) if prompt_shown => {
                Some(rows.child(database_error(prefix, &conn.id, err, cx)))
            }
            _ => None,
        };
    }
    Some(match state {
        Loadable::Loading => rows.child(status(p.muted).child("connecting…")),
        Loadable::Failed(err) => {
            let label = match err {
                LoadError::HostKeyUnknown { .. } => "host key",
                _ => "connection error",
            };
            rows.child(
                status(p.danger)
                    .child(Icon::new(IconName::CircleAlert).size(px(12.)).flex_none())
                    .child(label),
            )
            .when(prompt_shown, |d| {
                d.child(database_error(prefix, &conn.id, err, cx))
            })
        }
        Loadable::Ready(dbs) if dbs.is_empty() => rows.child(status(p.muted).child("no databases")),
        Loadable::Ready(dbs) => rows.children(
            dbs.iter()
                .map(|db| database_row(shell, p, prefix, conn, db, cx)),
        ),
    })
}

/// Which parts of `database_rows` draw: (database rows or connect state, connect prompt). The
/// prompt ignores `expanded`: collapsing must never hide a host-key or retry prompt.
fn shown_parts(expanded: bool, failed: bool, owns_active: bool) -> (bool, bool) {
    (expanded, failed && owns_active)
}

fn database_row(
    shell: &Shell,
    p: &Palette,
    prefix: &str,
    conn: &ConnectionConfig,
    db: &str,
    cx: &Context<Shell>,
) -> AnyElement {
    let key = WorktreeKey::new(conn.id.clone(), db.to_string());
    let active = shell.state.active_worktree_key() == Some(&key);
    let tabs = shell
        .state
        .worktree(&key)
        .map_or(0, |wt| wt.layouts().tabs().len());
    let badge = shell.state.badge_count(&key);
    let row_id = SharedString::from(format!("{prefix}-db-{}-{db}", conn.id));
    let target = key.clone();
    let row = div()
        .id(row_id.clone())
        .flex()
        .items_center()
        .gap_1p5()
        .px_2()
        .py(px(3.))
        .corner_md()
        .type_role(TypeRole::Body)
        .cursor_pointer()
        .when(active, |d| d.bg(rgb(p.selected)))
        .when(!active, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.focus.focus(window, cx);
            this.select_worktree(target.clone(), cx);
        }))
        .child(
            Icon::new(IconName::Database)
                .size(px(12.))
                .flex_none()
                .text_color(rgb(if active { p.accent } else { p.muted })),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(active, |d| {
                    d.font_weight(FontWeight::SEMIBOLD).text_color(rgb(p.text))
                })
                .child(db.to_string()),
        )
        .when(tabs > 0, |d| {
            d.child(
                div()
                    .flex_none()
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .child(if tabs == 1 {
                        "1 tab".to_string()
                    } else {
                        format!("{tabs} tabs")
                    }),
            )
        })
        .when(badge > 0, |d| d.child(approval_badge(p, badge)));
    if !active {
        return row.into_any_element();
    }
    let read_only = conn.access_mode == AccessMode::ReadOnly;
    let import_disabled = read_only || shell.is_import_running(&key);
    let menu = || {
        render_header_menu(
            cx.entity().downgrade(),
            conn.id.clone(),
            key.clone(),
            read_only,
            import_disabled,
        )
    };
    row.child(
        div().flex_none().my(px(-2.)).child(
            icon_button(
                SharedString::from(format!("{row_id}-actions")),
                IconName::Ellipsis,
                "Database actions",
            )
            .xsmall()
            .dropdown_menu(menu()),
        ),
    )
    .context_menu(menu())
    .into_any_element()
}

fn footer(shell: &Shell, p: &Palette, cx: &mut Context<Shell>) -> Div {
    let weak_help = cx.entity().downgrade();
    let help_menu = Popover::new("explorer-help-menu-popover")
        .anchor(Anchor::BottomLeft)
        .open(shell.help_menu_open)
        .on_open_change(move |open, _, cx| {
            weak_help
                .update(cx, |this, cx| this.set_help_menu_open(*open, cx))
                .ok();
        })
        .trigger(
            icon_button(
                "explorer-help-btn",
                IconName::CircleQuestionMark,
                "Help & Shortcuts",
            )
            .xsmall()
            .selected(shell.help_menu_open),
        )
        .p_1p5()
        .when(shell.help_menu_open, |pop| pop.child(render_help_menu(cx)));

    let mcp_active = shell.mcp_active();
    let mcp_button =
        div()
            .relative()
            .flex_none()
            .child(
                ghost_button("sidebar-mcp", "MCP", Some(IconName::Plug))
                    .xsmall()
                    .tooltip(if mcp_active {
                        "MCP Server (Active)"
                    } else {
                        "MCP Server"
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_mcp_dialog(window, cx)
                    })),
            )
            .when(mcp_active, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(1.))
                        .right(px(1.))
                        .size(px(7.))
                        .rounded_full()
                        .bg(rgb(p.success))
                        .border_1()
                        .border_color(rgb(canvas_color(p))),
                )
            });

    div()
        .flex_none()
        .flex()
        .flex_col()
        .child(
            pane_footer_frame(p)
                .px_2()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_0p5()
                        .child(
                            ghost_button(
                                "explorer-settings-btn",
                                "Settings",
                                Some(IconName::Settings),
                            )
                            .xsmall()
                            .tooltip(SETTINGS_TOOLTIP)
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.open_settings_dialog(window, cx)
                                },
                            )),
                        )
                        .child(help_menu),
                )
                .child(div().flex_1())
                .when(shell.version_copied, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.accent))
                            .child("Copied"),
                    )
                })
                .child(mcp_button),
        )
        .child(
            div().px_2().pb_1p5().child(
                ghost_button(
                    "sidebar-new-connection",
                    "New Connection",
                    Some(IconName::Plus),
                )
                .xsmall()
                .w_full()
                .on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.open_form(window, cx)),
                ),
            ),
        )
}

fn help_url_item(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    url: &'static str,
    p: &Palette,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    menu_item(id, icon, label, cx)
        .child(
            Icon::new(IconName::ArrowUpRight)
                .size_3()
                .flex_none()
                .text_color(rgb(p.muted)),
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.open_url(url);
            this.set_help_menu_open(false, cx);
        }))
}

fn render_help_menu(cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let version_row_label = concat!("Manta v", env!("CARGO_PKG_VERSION"));
    div()
        .w(ui_rem(HELP_MENU_WIDTH))
        .flex()
        .flex_col()
        .child(
            menu_item(
                "help-menu-shortcuts",
                IconName::Keyboard,
                "Keyboard Shortcuts",
                cx,
            )
            .child(kbd(SHORTCUTS_SHORTCUT_LABEL, cx).flex_none())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.set_help_menu_open(false, cx);
                this.open_shortcuts_dialog(window, cx);
            })),
        )
        .child(div().my_1().h(px(1.)).bg(rgb(p.border)))
        .child(help_url_item(
            "help-menu-docs",
            IconName::BookOpen,
            "Docs",
            DOCS_URL,
            &p,
            cx,
        ))
        .child(help_url_item(
            "help-menu-changelog",
            IconName::ScrollText,
            "Changelog",
            CHANGELOG_URL,
            &p,
            cx,
        ))
        .child(help_url_item(
            "help-menu-issues",
            IconName::MessageSquare,
            "Send Feedback / Issues",
            ISSUES_URL,
            &p,
            cx,
        ))
        .child(div().my_1().h(px(1.)).bg(rgb(p.border)))
        .child(help_url_item(
            "help-menu-github",
            IconName::Github,
            "GitHub",
            GITHUB_URL,
            &p,
            cx,
        ))
        .child(div().my_1().h(px(1.)).bg(rgb(p.border)))
        .child(
            menu_item("help-menu-version", IconName::Copy, version_row_label, cx)
                .child(
                    div()
                        .flex_none()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child("Copy"),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.copy_version_info(cx);
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::shown_parts;

    #[test]
    fn connect_prompt_shows_even_when_collapsed() {
        // A failed reconnect on the open database: prompt shown, collapsed or expanded.
        assert_eq!(shown_parts(false, true, true), (false, true));
        assert_eq!(shown_parts(true, true, true), (true, true));
        // The center shows the prompt when no database of the connection is open.
        assert_eq!(shown_parts(true, true, false), (true, false));
        assert_eq!(shown_parts(false, false, true), (false, false));
    }
}
