//! Left sidebar: a `42px` header (logo, search, toggle), the Connections tree (sections,
//! connections, their databases and objects; `db_tree_view`), the Agents list (all
//! connections, grouped by status, split from Connections by a draggable divider), and a footer
//! with Settings, Help, the MCP button and `+ New Connection`. Connect progress, host-key prompts
//! and errors render in the center or under the connection's tree row.

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Escape, Input};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use manta_app::ui::components::{InputSize, MantaInputExt as _, logo_or, popover_frame};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_org::{GroupBy, GroupOrder, SortBy, UNGROUPED_SECTION_KEY};
use manta_app::db_tree::RowKind;
use manta_app::explorer::Loadable;
use manta_app::sidebar::{AgentGroup, AgentRow, elapsed_label, group_agents};
use manta_app::state::now_ms;
use manta_app::ui::assets::APP_LOGO_ASSET;
use manta_app::ui::brand::agent_icon;
use manta_app::ui::chrome::{
    CornerExt as _, TypeStyleExt, empty_state, pane_footer_frame, segmented_switch, ui_rem,
};
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::components::{
    empty_view, error_state, ghost_button, icon_button, kbd, outline_button,
    primary_button,
};
use manta_app::ui::prefs::ConnectionViewPrefs;
use manta_app::ui::shortcuts::SHORTCUTS_SHORTCUT_LABEL;
use manta_app::ui::switch::MantaSwitch;
use manta_app::ui::theme_runtime::{palette, ui_scale_factor, with_alpha};
use manta_app::ui::tokens::{
    CONTROL_HEIGHT, Palette, ROW_HEIGHT, SIDEBAR_FOOTER_HEIGHT, SIDEBAR_HEADER_HEIGHT,
    SUB_ROW_HEIGHT, TAB_HEIGHT, TypeRole, canvas_color, field_fill, field_hover_fill,
};

use super::Shell;
use super::workspace_pane::status_glyph;
use super::db_tree_view::render_tree;
use super::explorer_pane::{
    DraggedConnection, DraggedGroup, approval_badge, group_edit_row,
    list_drop_tail,
};
use crate::views::connection_import_dialog::ImportTab;
use crate::views::plus_menu::menu_item;
use crate::views::window_frame;

const HELP_MENU_WIDTH: f32 = 234.;
const DISPLAY_POPOVER_WIDTH: f32 = 260.;

const SETTINGS_TOOLTIP: &str = if cfg!(target_os = "macos") {
    mark("Settings (Cmd+,)")
} else {
    mark("Settings (Ctrl+,)")
};

const SEARCH_HINT: &str = if cfg!(target_os = "macos") { "⌘K" } else { "Ctrl K" };

const DOCS_URL: &str = "https://github.com/manta-db/manta#readme";
const CHANGELOG_URL: &str = "https://github.com/manta-db/manta/releases";
const ISSUES_URL: &str = "https://github.com/manta-db/manta/issues";
const GITHUB_URL: &str = "https://github.com/manta-db/manta";

pub(super) fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> Div {
    let shell = &*shell;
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
        .child(command_bar(&p, cx))
        .child(
            div().flex_1().min_h_0().child(
                v_resizable("sidebar-split")
                    .child(
                        resizable_panel()
                            .size_range(px(120. * scale)..px(1200. * scale))
                            .child(connections(shell, &p, cx)),
                    )
                    .child(
                        resizable_panel()
                            .size(px(120. * scale))
                            .size_range(px(90. * scale)..px(1200. * scale))
                            .child(agents(shell, &p, cx)),
                    ),
            ),
        )
        .child(footer(shell, &p, cx))
}

/// The `46px` header doubles as the window's drag area; on macOS the traffic lights sit at its
/// left outside fullscreen, centered vertically with the sidebar toggle. When traffic lights are
/// absent (fullscreen, Linux, Windows), the Manta brand mark anchors the left edge instead.
fn header(
    p: &Palette,
    top_left: Pixels,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let traffic_inset = window_frame::needs_traffic_light_inset(window);
    window_frame::drag_region("sidebar-header", window, cx)
        .h(ui_rem(SIDEBAR_HEADER_HEIGHT))
        .flex_none()
        .map(|d| {
            if traffic_inset {
                d.pl(px(window_frame::TRAFFIC_LIGHTS_WIDTH))
            } else {
                d.pl(ui_rem(12.))
            }
        })
        .pr(ui_rem(10.))
        .pt(ui_rem(SIDEBAR_HEADER_HEIGHT - TAB_HEIGHT))
        .rounded_tl(top_left)
        .flex()
        .items_center()
        .gap(ui_rem(8.))
        .when(!traffic_inset, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_rem(7.))
                    .child(img(APP_LOGO_ASSET).size(ui_rem(17.)).flex_none())
                    .child(
                        div()
                            .type_role(TypeRole::Control)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .child("Manta"),
                    ),
            )
        })
        .child(div().flex_1())
        .child(
            // Occluding wrapper: Windows hit-tests the header as a caption unless this occludes it.
            div().flex_none().occlude().child(
                icon_button(
                    "sidebar-toggle",
                    IconName::PanelLeftClose,
                    tr("Hide Sidebar (Ctrl+B)"),
                )
                .size(ButtonSize::Icon)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_explorer(cx))),
            ),
        )
}

/// Full-width Command Palette trigger tucked cleanly beneath the sidebar header.
fn command_bar(p: &Palette, cx: &mut Context<Shell>) -> Div {
    div()
        .px(ui_rem(10.))
        .pt(px(2.))
        .pb(ui_rem(8.))
        .flex_none()
        .child(
        div()
            .id("sidebar-search")
            .w_full()
            .h(ui_rem(CONTROL_HEIGHT))
            .px(ui_rem(9.))
            .flex()
            .items_center()
            .gap(ui_rem(7.))
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(field_fill(p)))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(field_hover_fill(p))))
            .type_role(TypeRole::Control)
            .text_color(rgb(p.muted))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.open_palette(None, window, cx)
            }))
            .child(
                Icon::new(IconName::Search)
                    .size(ui_rem(13.))
                    .text_color(rgb(p.muted)),
            )
            .child(div().flex_1().min_w_0().truncate().child(tr("Search or run…")))
            .child(
                div()
                    .flex_none()
                    .px(ui_rem(5.))
                    .py(px(1.))
                    .corner_sm()
                    .bg(with_alpha(p.text, 0.04))
                    .border_1()
                    .border_color(with_alpha(p.text, 0.06))
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .child(SEARCH_HINT),
            ),
    )
}

/// The Connections section: its header, the search input, and the list.
fn connections(shell: &Shell, p: &Palette, cx: &mut Context<Shell>) -> Div {
    let filter = shell.connection_filter(cx);
    let has_connections = matches!(&shell.connections, Loadable::Ready(list) if !list.is_empty());

    let body = match &shell.connections {
        Loadable::Loading => empty_state(p, tr("Loading connections…")).into_any_element(),
        Loadable::Failed(err) => error_state(
            trf!("Could not read connections: {err}", err = err),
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
            empty_view(IconName::Database, tr("No connections yet"), cx)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1p5()
                        .child(
                            primary_button(
                                "empty-new-connection",
                                tr("New connection"),
                                Some(IconName::Plus),
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| this.open_form(window, cx),
                            )),
                        )
                        .child(
                            ghost_button(
                                "empty-import-connections",
                                tr("Import / Detect…"),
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
                                tr("Open Data File…"),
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
                                tr("Team / .manta…"),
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
        Loadable::Ready(_) => {
            if shell.tree_rows.iter().all(|r| r.kind == RowKind::Footnote) {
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
                            .child(tr("No matching connections")),
                    )
                    .child(
                        ghost_button("clear-conn-filters", tr("Clear filters"), None)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.clear_connection_filters(window, cx)
                            })),
                    )
                    .into_any_element()
            } else {
                let ungrouped_header = shell.tree_rows.iter().any(|r| {
                    matches!(&r.kind, RowKind::Section { key, .. } if key == UNGROUPED_SECTION_KEY)
                });
                let drop_tail = cx.has_active_drag() && shell.can_drop_into_groups(cx);
                // shortcut: the new-group input sits above the tree instead of after the last
                // group (the tree has no row for it); give it a row kind if that reads wrong.
                let new_group = shell
                    .group_edit
                    .as_ref()
                    .is_some_and(|e| e.target.is_none());
                div()
                    .id("connection-list")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .on_drop(cx.listener(|this, dragged: &DraggedConnection, _, cx| {
                        this.drop_connection(dragged, cx);
                    }))
                    .on_drop(cx.listener(|this, dragged: &DraggedGroup, _, cx| {
                        this.drop_group(dragged, cx);
                    }))
                    .when(new_group, |d| d.child(group_edit_row(shell, p)))
                    .child(div().flex_1().min_h_0().child(render_tree(shell, cx)))
                    .when(drop_tail, |d| {
                        d.child(list_drop_tail(shell, p, ungrouped_header, cx))
                    })
                    .into_any_element()
            }
        }
    };

    let query_non_empty = !filter.query.trim().is_empty();
    let view_this = cx.entity().downgrade();
    let can_new_group =
        shell.ui_prefs.connection_view.group_by == GroupBy::Group && !filter.is_active();

    let filter_visible = has_connections && (shell.conn_filter_open || query_non_empty);
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(with_alpha(p.border, 0.7))
        .child(
            div()
                .flex()
                .items_center()
                .gap_0p5()
                .h(ui_rem(32.))
                .pl(ui_rem(12.))
                .pr(ui_rem(10.))
                .pt(px(4.))
                .child(
                    div()
                        .type_role(TypeRole::GroupLabel)
                        .text_color(rgb(p.muted))
                        .child(tr("Connections")),
                )
                .child(div().flex_1())
                .when(has_connections, |d| {
                    d.child(
                        icon_button(
                            "toggle-conn-filter",
                            IconName::Search,
                            if filter_visible {
                                tr("Hide filter")
                            } else {
                                tr("Filter connections & tables")
                            },
                        )
                        .size(ButtonSize::IconSm)
                        .selected(filter_visible)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.toggle_connection_filter(window, cx)
                        })),
                    )
                })
                .child(display_popover(shell, p, cx))
                .child(
                    icon_button(
                        "conn-view-options",
                        IconName::Ellipsis,
                        tr("Connection options"),
                    )
                    .size(ButtonSize::IconSm)
                    .dropdown_menu(move |menu, _, _| {
                        let (group_this, import_this, collapse_this) =
                            (view_this.clone(), view_this.clone(), view_this.clone());
                        menu.item(
                            MenuItem::new(tr("New group"))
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
                            MenuItem::new(tr("Import / Detect…"))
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
                        .separator()
                        .item(
                            MenuItem::new(tr("Collapse all"))
                                .icon(IconName::ChevronsDownUp)
                                .on_click(move |_, _, cx| {
                                    collapse_this
                                        .update(cx, |this, cx| this.collapse_all_tree(cx))
                                        .ok();
                                }),
                        )
                    }),
                )
                .child(
                    div()
                        .ml(px(2.))
                        .corner_sm()
                        .bg(with_alpha(p.text, 0.08))
                        .child(
                            icon_button("new-connection", IconName::Plus, tr("New connection"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.open_form(window, cx)
                                })),
                        ),
                ),
        )
        .when(filter_visible, |d| {
            d.child(
                div()
                    .px(ui_rem(10.))
                    .pt(px(2.))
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
                                    .h(ui_rem(26.))
                                    .corner_md()
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .bg(rgb(field_fill(p)))
                                    // `Esc` clears and collapses the filter; `↓` enters the tree.
                                    .capture_action(cx.listener(
                                        |this, _: &Escape, window, cx| {
                                            cx.stop_propagation();
                                            this.close_connection_filter(window, cx);
                                        },
                                    ))
                                    .on_key_down(cx.listener(
                                        |this, ev: &KeyDownEvent, window, cx| {
                                            if ev.keystroke.key == "down"
                                                && !ev.keystroke.modifiers.modified()
                                            {
                                                this.focus_tree_from_filter(window, cx);
                                                cx.stop_propagation();
                                            }
                                        },
                                    ))
                                    .child(
                                        Input::new(&shell.conn_filter)
                                            .manta_input(InputSize::Regular)
                                            .h_full()
                                            .appearance(false),
                                    ),
                            )
                            .child(
                                icon_button(
                                    "clear-conn-search",
                                    IconName::Close,
                                    tr("Close filter"),
                                )
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| {
                                        this.close_connection_filter(window, cx);
                                    },
                                )),
                            ),
                    ),
            )
        })
        .when_some(shell.delete_error.clone(), |d, err| {
            d.child(
                div()
                    .pl(ui_rem(14.))
                    .pr_2()
                    .pb_1()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(err),
            )
        })
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
}

/// The Agents section: a count header, then agents grouped Needs you / Done / Working / Idle /
/// Exited.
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
            AgentGroup::NeedsYou => p.warning,
            AgentGroup::Done => p.success,
            AgentGroup::Working => p.accent,
            AgentGroup::Idle | AgentGroup::Exited => p.muted,
        };
        list = list.child(
            div()
                .h(ui_rem(SUB_ROW_HEIGHT))
                .px_2()
                .flex()
                .items_center()
                .type_role(TypeRole::GroupLabel)
                .text_color(rgb(colour))
                .child(group.label()),
        );
        for row in rows {
            let selected = shell.agents.get(&row.session_id).is_some_and(|a| {
                active.is_some_and(|(key, tab)| key == &a.worktree && tab == a.tab)
            });
            list = list.child(agent_row(shell, p, row, selected, now, cx));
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
                .h(ui_rem(ROW_HEIGHT))
                .px_2()
                .flex()
                .items_center()
                .type_role(TypeRole::GroupLabel)
                .text_color(rgb(p.muted))
                .child(trf!("Agents {total}", total = total)),
        )
        .child(if total == 0 {
            div()
                .px_3()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(tr("No agents running"))
                .into_any_element()
        } else {
            list.id("agent-list").flex_1().overflow_y_scroll().into_any_element()
        })
}

fn agent_row(
    shell: &Shell,
    p: &Palette,
    row: AgentRow,
    selected: bool,
    now: u64,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let agent = shell.agents.get(&row.session_id);
    let session_id = row.session_id.clone();
    let settled = row.settled;
    div()
        .id(format!("agent-{}", row.session_id))
        .h(ui_rem(ROW_HEIGHT))
        .mx_1()
        .px_2()
        .flex()
        .flex_none()
        .items_center()
        .gap(ui_rem(9.))
        .corner_md()
        .type_role(TypeRole::Body)
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
            if this.click_peeks(&session_id, ev.modifiers().secondary(cx), settled) {
                this.peek_agent(&session_id, window, cx)
            } else {
                this.focus_agent(&session_id, window, cx)
            }
        }))
        .children(agent.map(|a| {
            logo_or(agent_icon(&a.id), 15., cx, |i| {
                i.size(ui_rem(15.)).text_color(rgb(p.muted))
            })
        }))
        .child(
            div()
                .text_color(rgb(if selected { p.text } else { p.muted }))
                .flex_none()
                .max_w(ui_rem(110.))
                .truncate()
                .child(row.title),
        )
        .when(row.settled, |d| {
            d.child(
                div()
                    .flex_none()
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .child(tr("settled")),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_role(TypeRole::GroupLabel)
                .text_color(rgb(p.muted))
                .child(row.connection_name),
        )
        .child(if row.pending > 0 {
            approval_badge(p, row.pending)
        } else {
            div()
                .flex_none()
                .text_role(TypeRole::GroupLabel)
                .text_color(rgb(p.muted))
                .child(elapsed_label(now, row.changed_at_ms))
        })
        .child(
            div()
                .w(ui_rem(14.))
                .flex_none()
                .flex()
                .justify_center()
                .child(status_glyph(row.state, p)),
        )
}

/// Header Display popover: every connection-list view option, applied as soon as it changes.
fn display_popover(shell: &Shell, p: &Palette, cx: &mut Context<Shell>) -> impl IntoElement {
    let open = shell.display_menu_open;
    let view = shell.ui_prefs.connection_view;
    let weak = cx.entity().downgrade();
    let weak_fav = weak.clone();

    let label = |text: &'static str| {
        div()
            .type_role(TypeRole::Secondary)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.muted))
            .child(text)
    };
    let seg =
        |id: &'static str, text: &'static str, on: bool, change: fn(&mut ConnectionViewPrefs)| {
            MantaButton::new(id)
                .label(text)
                .ghost()
                .size(ButtonSize::Compact)
                .flex_1()
                .selected(on)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_connection_view(change, cx)
                }))
        };
    let group_by = segmented_switch(
        p,
        [
            seg(
                "display-by-none",
                tr("None"),
                view.group_by == GroupBy::None,
                |v| v.group_by = GroupBy::None,
            ),
            seg(
                "display-by-group",
                tr("Group"),
                view.group_by == GroupBy::Group,
                |v| v.group_by = GroupBy::Group,
            ),
            seg(
                "display-by-tag",
                tr("Tag"),
                view.group_by == GroupBy::Tag,
                |v| v.group_by = GroupBy::Tag,
            ),
            seg(
                "display-by-engine",
                tr("Engine"),
                view.group_by == GroupBy::Engine,
                |v| v.group_by = GroupBy::Engine,
            ),
        ],
    );
    let sort = segmented_switch(
        p,
        [
            seg(
                "display-sort-manual",
                tr("Manual"),
                view.sort_by == SortBy::Manual,
                |v| v.sort_by = SortBy::Manual,
            ),
            seg(
                "display-sort-name",
                tr("Name A–Z"),
                view.sort_by == SortBy::Name,
                |v| v.sort_by = SortBy::Name,
            ),
        ],
    );
    let group_order = segmented_switch(
        p,
        [
            seg(
                "display-order-manual",
                tr("Manual"),
                view.group_order == GroupOrder::Manual,
                |v| v.group_order = GroupOrder::Manual,
            ),
            seg(
                "display-order-name",
                tr("Name A–Z"),
                view.group_order == GroupOrder::Name,
                |v| v.group_order = GroupOrder::Name,
            ),
        ],
    );
    let pill =
        |id: &'static str,
         text: &'static str,
         icon: IconName,
         on: bool,
         change: fn(&mut ConnectionViewPrefs)| {
            outline_button(id, text, Some(icon))
                .size(ButtonSize::Compact)
                .selected(on)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_connection_view(change, cx)
                }))
        };
    let show_on_row = div()
        .flex()
        .gap_1p5()
        .child(pill(
            "display-show-group",
            tr("Group"),
            IconName::Folder,
            view.show_group,
            |v| v.show_group = !v.show_group,
        ))
        .child(pill(
            "display-show-tags",
            tr("Tags"),
            IconName::Tag,
            view.show_tags,
            |v| v.show_tags = !v.show_tags,
        ));
    let favorites = MantaSwitch::new("display-favorites-only")
        .checked(view.favorites_only)
        .label(tr("Favorites only"))
        .on_click(move |checked, _, cx| {
            let checked = *checked;
            weak_fav
                .update(cx, |this, cx| {
                    this.set_connection_view(|v| v.favorites_only = checked, cx)
                })
                .ok();
        });

    Popover::new("conn-display-popover")
        .anchor(Anchor::TopRight)
        .open(open)
        .on_open_change(move |open, _, cx| {
            weak.update(cx, |this, cx| this.set_display_menu_open(*open, cx))
                .ok();
        })
        .trigger(
            icon_button("conn-display", IconName::SlidersHorizontal, tr("Display"))
                .size(ButtonSize::IconSm)
                .selected(open || !view.is_default_view()),
        )
        .map(|pop| popover_frame(pop, cx))
        .when(open, |pop| {
            pop.child(
                div()
                    .w(ui_rem(DISPLAY_POPOVER_WIDTH))
                    .p_1p5()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(label(tr("Group by")))
                    .child(group_by.w_full())
                    .child(label(tr("Sort")))
                    .child(sort.w_full())
                    .when(view.group_by == GroupBy::Group, |d| {
                        d.child(label(tr("Group order"))).child(group_order.w_full())
                    })
                    .child(label(tr("Show on row")))
                    .child(show_on_row)
                    .child(div().pt_1().child(favorites)),
            )
        })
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
                tr("Help & Shortcuts"),
            )
            .size(ButtonSize::Icon)
            .selected(shell.help_menu_open),
        )
        .map(|pop| popover_frame(pop, cx))
        .when(shell.help_menu_open, |pop| pop.child(render_help_menu(cx)));

    let mcp_active = shell.mcp_active();
    let mcp_button =
        div()
            .relative()
            .flex_none()
            .child(
                ghost_button("sidebar-mcp", "MCP", Some(IconName::Plug))
                    .size(ButtonSize::Regular)
                    .px(ui_rem(8.))
                    .icon_size(15.)
                    .content_gap(9.)
                    .text_color(rgb(p.muted))
                    .tooltip(if mcp_active {
                        tr("MCP Server (Active)")
                    } else {
                        tr("MCP Server")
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
                        .size(ui_rem(7.))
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
                .h(ui_rem(SIDEBAR_FOOTER_HEIGHT))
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
                                tr("Settings"),
                                Some(IconName::Settings),
                            )
                            .size(ButtonSize::Regular)
                            .px(ui_rem(8.))
                            .icon_size(15.)
                            .content_gap(9.)
                            .text_color(rgb(p.muted))
                            .tooltip(tr(SETTINGS_TOOLTIP))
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
                            .child(tr("Copied")),
                    )
                })
                .child(mcp_button),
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
    let version_row_label = format!("Manta v{}", manta_app::update::version::display_version());
    div()
        .w(ui_rem(HELP_MENU_WIDTH))
        .flex()
        .flex_col()
        .child(
            menu_item(
                "help-menu-shortcuts",
                IconName::Keyboard,
                tr("Keyboard Shortcuts"),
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
            tr("Docs"),
            DOCS_URL,
            &p,
            cx,
        ))
        .child(help_url_item(
            "help-menu-changelog",
            IconName::ScrollText,
            tr("Changelog"),
            CHANGELOG_URL,
            &p,
            cx,
        ))
        .child(help_url_item(
            "help-menu-issues",
            IconName::MessageSquare,
            tr("Send Feedback / Issues"),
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
            menu_item("help-menu-version", IconName::Copy, &version_row_label, cx)
                .child(
                    div()
                        .flex_none()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("Copy")),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.copy_version_info(cx);
                })),
        )
}
