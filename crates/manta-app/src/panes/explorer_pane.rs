//! Unified left Explorer pane (`250px` default, `180..400px` resizable):
//! - When a connection is selected: optional `EnvTag::Prod` safety strip, `44px` Connection /
//!   Database Switcher header + `320px` Switcher Popover, optional Pinned Connections strip,
//!   `32px` inline object filter, and filtered object tree (`Saved queries`, `Schemas -> Tables /
//!   Views`, `Routines`, `Live agents`), plus SSH host-key trust & error states.
//! - When no connection is selected: full Connections list with Favorites, Groups, Ungrouped,
//!   live search/favorites/tag filtering, 1-click star toggle, `⋯` / right-click menus, `+ New`,
//!   and `Import / Detect…`.

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Selectable, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_org::{
    ConnectionFilter, ConnectionSection, DropPos, GroupBy, GroupOrder, SectionKind, SortBy,
    build_sections, set_connection_group,
};
use manta_app::connection_url::copy_text;
use manta_app::ui::prefs::ConnectionViewPrefs;
use manta_app::explorer::{
    FilteredExplorer, LoadError, Loadable, RoutineGroup, SchemaGroup, filter_explorer_tree,
    group_routines, kind_heading, shows_schema_level, tree_schemas,
};
use manta_app::grid::{object_ref, split_object_ref};
use manta_app::state::TabKind;
use manta_app::table_ops::TableOpKind;
use manta_app::ui::brand::agent_icon;
use manta_app::ui::chrome::{TypeStyleExt, empty_state, prod_safety_strip, status_footer_frame, ui_rem};
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, COUNT_CHIP_ALPHA, composite, empty_view, engine_badge, env_dot,
    error_state, ghost_button, icon_button, kbd, primary_button, section_label,
};
use manta_app::ui::shortcuts::SHORTCUTS_SHORTCUT_LABEL;
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::{Palette, STATUS_FOOTER_HEIGHT, SUB_STRIP_HEIGHT, TypeRole};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::RoutineInfo;
use manta_drivers::sql_util::quote_qualified;

use super::Shell;
use crate::views::backup_restore_dialog::BackupRestoreTab;
use crate::views::connection_import_dialog::ImportTab;
use crate::views::plus_menu::menu_item;
use crate::views::routine_view::routine_icon;

const MENU_WIDTH: f32 = 184.;
const HELP_MENU_WIDTH: f32 = 234.;
const SWITCHER_WIDTH: f32 = 320.;
const MAX_VISIBLE_TAGS: usize = 3;
const INDENT: f32 = 12.;

const SETTINGS_TOOLTIP: &str = if cfg!(target_os = "macos") {
    "Settings (Cmd+,)"
} else {
    "Settings (Ctrl+,)"
};

const DOCS_URL: &str = "https://github.com/manta-db/manta#readme";
const CHANGELOG_URL: &str = "https://github.com/manta-db/manta/releases";
const ISSUES_URL: &str = "https://github.com/manta-db/manta/issues";
const GITHUB_URL: &str = "https://github.com/manta-db/manta";

const ER_DIAGRAM_HEADER_TOOLTIP: &str = if cfg!(target_os = "macos") {
    "View ER Diagram (Cmd+Shift+D)"
} else {
    "View ER Diagram (Ctrl+Shift+D)"
};

/// `Selectable` trigger wrapper so custom headers/buttons can open a `Popover`.
#[derive(IntoElement)]
struct PopoverTrigger {
    base: Stateful<Div>,
    selected: bool,
}

impl Selectable for PopoverTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for PopoverTrigger {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        self.base.when(self.selected, |d| d.bg(rgb(p.hover)))
    }
}

/// `⚠ N`: approvals waiting in a database or connection that is not currently active.
pub(crate) fn approval_badge(p: &Palette, count: usize) -> Div {
    div()
        .flex_none()
        .type_role(TypeRole::Micro)
        .text_color(rgb(p.warning))
        .child(format!("⚠ {count}"))
}

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    match shell
        .state
        .selected_connection()
        .and_then(|id| shell.connection(id))
    {
        Some(conn) => render_connected(shell, conn, cx),
        None => render_unconnected(shell, cx),
    }
}

fn pane_shell(p: &Palette) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(rgb(p.sidebar))
        .border_r_1()
        .border_color(rgb(p.border))
}

fn explorer_footer(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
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

    status_footer_frame(&p)
        .h(ui_rem(STATUS_FOOTER_HEIGHT))
        .px_2()
        .gap_1()
        .justify_between()
        .child(
            div()
                .flex()
                .items_center()
                .gap_0p5()
                .child(
                    icon_button("explorer-settings-btn", IconName::Settings, SETTINGS_TOOLTIP)
                        .xsmall()
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_settings_dialog(window, cx)
                        })),
                )
                .child(help_menu),
        )
        .child(
            div()
                .flex_none()
                .type_role(TypeRole::Micro)
                .text_color(rgb(if shell.version_copied {
                    p.accent
                } else {
                    p.muted
                }))
                .child(if shell.version_copied {
                    "Copied"
                } else {
                    concat!("v", env!("CARGO_PKG_VERSION"))
                }),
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

// ---------------------------------------------------------------------------
// Case B: No connection selected (full Connections list)
// ---------------------------------------------------------------------------

fn render_unconnected(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let filter = shell.connection_filter(cx);
    let has_connections = matches!(&shell.connections, Loadable::Ready(list) if !list.is_empty());

    let body = match &shell.connections {
        Loadable::Loading => empty_state(&p, "Loading connections…").into_any_element(),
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
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_import_connections_dialog(ImportTab::Client, window, cx)
                            })),
                        )
                        .child(
                            ghost_button(
                                "empty-open-data-file",
                                "Open Data File…",
                                Some(IconName::File),
                            )
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_data_file_picker(window, cx);
                            })),
                        )
                        .child(
                            ghost_button(
                                "empty-manta-bundle",
                                "Team / .manta…",
                                Some(IconName::Folder),
                            )
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_manta_bundle_dialog(window, cx);
                            })),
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
                                render_section(shell, &p, "conn", true, sec, &filter, cx)
                                    .into_any_element()
                            })
                            .collect();
                        if shell.group_edit.as_ref().is_some_and(|e| e.target.is_none()) {
                            rows.insert(new_row_at, group_edit_row(shell, &p).into_any_element());
                        }
                        rows
                    })
                    .when(drop_tail, |d| {
                        d.child(list_drop_tail(shell, &p, ungrouped_header, cx))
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

    pane_shell(&p)
        .child(
            div()
                .flex()
                .items_center()
                .gap_0p5()
                .pl(px(14.))
                .pr_2()
                .pt_1p5()
                .pb_1()
                .child(section_label("Connections", None, cx))
                .child(div().flex_1())
                .child(
                    icon_button(
                        "import-connections",
                        IconName::Import,
                        "Import or detect connections",
                    )
                    .xsmall()
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_import_connections_dialog(ImportTab::Client, window, cx)
                    })),
                )
                .child(
                    icon_button("new-connection-group", IconName::Folder, "New group")
                        .xsmall()
                        .disabled(!can_new_group)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.start_group_edit(None, window, cx)
                        })),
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
                                    .child(Input::new(&shell.conn_filter).xsmall()),
                            )
                            .when(query_non_empty, |d| {
                                d.child(
                                    icon_button("clear-conn-search", IconName::Close, "Clear search")
                                        .xsmall()
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.conn_filter.update(cx, |s, cx| {
                                                    s.set_value("", window, cx)
                                                });
                                                cx.notify();
                                            },
                                        )),
                                )
                            })
                            .child(
                                icon_button("conn-view-options", IconName::Settings, "View options")
                                    .xsmall()
                                    .selected(view_prefs.favorites_only)
                                    .dropdown_menu(move |menu, window, cx| {
                                        connection_view_menu(menu, &view_this, view_prefs, window, cx)
                                    }),
                            ),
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
                                    .rounded(px(5.))
                                    .bg(rgb(composite(p.accent, ACCESS_PILL_ALPHA, p.sidebar)))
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
        .child(explorer_footer(shell, cx))
}

// ---------------------------------------------------------------------------
// Case A: Connection selected (Switcher + Optional Pinned Strip + Object Tree)
// ---------------------------------------------------------------------------

fn render_connected(shell: &Shell, conn: &ConnectionConfig, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let active_key = shell
        .state
        .active_worktree_key()
        .filter(|k| k.connection_id == conn.id)
        .cloned();
    let tree_query = shell.tree_filter.read(cx).value().to_string();
    let show_filter = active_key.is_some();

    let body = match shell.databases.get(&conn.id) {
        None | Some(Loadable::Loading) => empty_state(&p, "Loading databases…").into_any_element(),
        Some(Loadable::Failed(err)) => {
            database_error(&conn.id, err, cx).into_any_element()
        }
        Some(Loadable::Ready(dbs)) if dbs.is_empty() => {
            empty_state(&p, "No databases").into_any_element()
        }
        Some(Loadable::Ready(_)) => match active_key.as_ref() {
            Some(key) => render_active_database_tree(shell, conn, key, &tree_query, cx),
            None => empty_state(&p, "Select a database from the switcher above").into_any_element(),
        },
    };

    pane_shell(&p)
        .children(prod_safety_strip(conn.env_tag))
        .child(switcher_header(shell, conn, active_key.as_ref(), cx))
        .when(shell.ui_prefs.explorer_pin_connections, |d| {
            d.child(pinned_connections_strip(shell, cx))
        })
        .when_some(shell.delete_error.clone(), |d, err| {
            d.child(
                div()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(err),
            )
        })
        .when(show_filter, |d| {
            d.child(
                div()
                    .h(ui_rem(SUB_STRIP_HEIGHT))
                    .flex_none()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_1()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&shell.tree_filter)
                                .xsmall()
                                .prefix(Icon::new(IconName::Search).size(px(12.))),
                        ),
                    )
                    .when(!tree_query.trim().is_empty(), |d| {
                        d.child(
                            icon_button(
                                "clear-tree-filter",
                                IconName::Close,
                                "Clear object filter",
                            )
                            .xsmall()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.tree_filter
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                cx.notify();
                            })),
                        )
                    }),
            )
        })
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
        .child(explorer_footer(shell, cx))
}

fn switcher_header(
    shell: &Shell,
    conn: &ConnectionConfig,
    active_key: Option<&WorktreeKey>,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let db_subtitle = match (active_key, shell.databases.get(&conn.id)) {
        (Some(k), _) => k.database.clone(),
        (None, None | Some(Loadable::Loading)) => "connecting…".into(),
        (None, Some(Loadable::Failed(_))) => "connection error".into(),
        (None, Some(Loadable::Ready(dbs))) if dbs.is_empty() => "no databases".into(),
        (None, Some(Loadable::Ready(_))) => "select database".into(),
    };
    let other_pending = shell.state.connection_badge_count(&conn.id);
    let trigger = PopoverTrigger {
        base: div()
            .id("explorer-switcher-trigger")
            .flex_1()
            .min_w_0()
            .h(ui_rem(SUB_STRIP_HEIGHT))
            .px_1p5()
            .rounded(px(6.))
            .flex()
            .items_center()
            .gap_1p5()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.hover)))
            .child(engine_badge(conn.engine, px(18.), cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .type_role(TypeRole::Body)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text))
                                    .child(conn.name.clone()),
                            )
                            .child(env_dot(conn.env_tag, cx).flex_none()),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .truncate()
                            .child(db_subtitle),
                    ),
            )
            .when(other_pending > 0, |d| {
                d.child(approval_badge(&p, other_pending))
            })
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(12.))
                    .flex_none()
                    .text_color(rgb(p.muted)),
            ),
        selected: shell.switcher_open,
    };

    let weak_switcher = cx.entity().downgrade();
    let switcher_popover = Popover::new("explorer-switcher-popover")
        .anchor(Anchor::TopLeft)
        .open(shell.switcher_open)
        .track_focus(&shell.switcher_filter.focus_handle(cx))
        .on_open_change(move |open, window, cx| {
            weak_switcher
                .update(cx, |this, cx| {
                    this.set_explorer_switcher_open(*open, window, cx)
                })
                .ok();
        })
        .trigger(trigger)
        .p_1p5()
        .when(shell.switcher_open, |pop| {
            pop.child(render_switcher_popover(shell, conn, active_key, cx))
        });

    let read_only = conn.access_mode == AccessMode::ReadOnly;
    let weak_menu = cx.entity().downgrade();
    let conn_id = conn.id.clone();
    let active_for_menu = active_key.cloned();
    let import_disabled = read_only
        || active_for_menu
            .as_ref()
            .is_some_and(|k| shell.is_import_running(k));

    let header_menu = Popover::new("explorer-header-menu-popover")
        .anchor(Anchor::TopLeft)
        .open(shell.explorer_menu_open)
        .on_open_change(move |open, _, cx| {
            weak_menu
                .update(cx, |this, cx| this.set_explorer_menu_open(*open, cx))
                .ok();
        })
        .trigger(
            icon_button(
                "explorer-header-actions",
                IconName::Ellipsis,
                "Database and connection actions",
            )
            .xsmall()
            .selected(shell.explorer_menu_open),
        )
        .p_1p5()
        .when(shell.explorer_menu_open, |pop| {
            pop.child(render_header_menu(
                &conn_id,
                active_for_menu.as_ref(),
                read_only,
                import_disabled,
                cx,
            ))
        });

    div()
        .h(ui_rem(44.))
        .flex_none()
        .pl_2()
        .pr_1p5()
        .flex()
        .items_center()
        .gap_1()
        .border_b_1()
        .border_color(rgb(p.border))
        .child(div().flex_1().min_w_0().child(switcher_popover))
        .when_some(active_key.cloned(), |d, key| {
            d.child(
                icon_button(
                    "explorer-refresh-objects",
                    IconName::RefreshCw,
                    "Refresh tables and views",
                )
                .xsmall()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.load_objects(key.clone(), cx);
                    cx.notify();
                })),
            )
        })
        .child(header_menu)
}

fn render_switcher_popover(
    shell: &Shell,
    conn: &ConnectionConfig,
    active_key: Option<&WorktreeKey>,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let query = shell.switcher_filter.read(cx).value().to_string();
    let query_lower = query.trim().to_lowercase();

    let dbs: Vec<String> = match shell.databases.get(&conn.id) {
        Some(Loadable::Ready(list)) => list
            .iter()
            .filter(|db| query_lower.is_empty() || db.to_lowercase().contains(&query_lower))
            .cloned()
            .collect(),
        _ => Vec::new(),
    };

    let conn_filter = ConnectionFilter {
        query: query.clone(),
        favorites_only: false,
        tag: None,
    };
    let sections = match &shell.connections {
        Loadable::Ready(list) => build_sections(list, &shell.section_view(false), &conn_filter),
        _ => Vec::new(),
    };

    let has_dbs = !dbs.is_empty();
    let has_results = has_dbs || !sections.is_empty();
    let pinned = shell.ui_prefs.explorer_pin_connections;

    let highlight = shell.switcher_highlight;
    let db_len = dbs.len();

    div()
        .w(ui_rem(SWITCHER_WIDTH))
        .flex()
        .flex_col()
        .gap_1p5()
        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
            let key = ev.keystroke.key.to_ascii_lowercase();
            match key.as_str() {
                "down" => {
                    this.step_switcher_highlight(1, cx);
                    cx.stop_propagation();
                }
                "up" => {
                    this.step_switcher_highlight(-1, cx);
                    cx.stop_propagation();
                }
                "enter" => {
                    this.confirm_switcher_highlight(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
        }))
        .child(
            div().flex().items_center().gap_1().child(
                div().flex_1().min_w_0().child(
                    Input::new(&shell.switcher_filter)
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).size_3p5()),
                ),
            ),
        )
        .child(
            div()
                .id("explorer-switcher-list")
                .max_h(px(340.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1()
                .when(!has_results, |d| {
                    d.child(
                        div()
                            .px_2()
                            .py_3()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child("No matching connections or databases"),
                    )
                })
                .when(has_dbs, |d| {
                    let db_count = dbs.len();
                    let conn_id = conn.id.clone();
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .child(section_label("Databases", Some(db_count), cx)),
                            )
                            .children(dbs.into_iter().enumerate().map(|(idx, db)| {
                                let key = WorktreeKey::new(conn_id.clone(), db.clone());
                                let is_active = active_key == Some(&key);
                                let is_hi = highlight == idx;
                                let badge = shell.state.badge_count(&key);
                                let target = key.clone();
                                div()
                                    .id(("switcher-db", idx))
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .px_2()
                                    .py_1()
                                    .rounded(px(6.))
                                    .type_role(TypeRole::Body)
                                    .cursor_pointer()
                                    .when(is_active || is_hi, |r| r.bg(rgb(p.selected)))
                                    .when(!is_active && !is_hi, |r| r.hover(|s| s.bg(rgb(p.hover))))
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.set_explorer_switcher_open(false, window, cx);
                                            this.focus.focus(window, cx);
                                            this.select_worktree(target.clone(), cx);
                                        },
                                    ))
                                    .child(
                                        Icon::new(IconName::Database)
                                            .size(px(13.))
                                            .flex_none()
                                            .text_color(rgb(if is_active {
                                                p.accent
                                            } else {
                                                p.muted
                                            })),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .when(is_active, |t| {
                                                t.font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(p.text))
                                            })
                                            .child(db),
                                    )
                                    .when(badge > 0, |r| r.child(approval_badge(&p, badge)))
                                    .when(is_active, |r| {
                                        r.child(
                                            Icon::new(IconName::Check)
                                                .size(px(12.))
                                                .flex_none()
                                                .text_color(rgb(p.accent)),
                                        )
                                    })
                            })),
                    )
                })
                .when(has_dbs && !sections.is_empty(), |d| {
                    d.child(div().my_0p5().h(px(1.)).bg(rgb(p.border)))
                })
                .children(
                    sections
                        .into_iter()
                        .scan(db_len, |offset, sec| {
                            let start = *offset;
                            *offset += sec.items.len();
                            let hi_in_sec = highlight
                                .checked_sub(start)
                                .filter(|&i| i < sec.items.len());
                            Some((sec, hi_in_sec))
                        })
                        .map(|(sec, hi_in_sec)| {
                            render_switcher_connection_section(
                                shell,
                                &p,
                                sec,
                                !query_lower.is_empty(),
                                hi_in_sec,
                                cx,
                            )
                        }),
                ),
        )
        .child(
            div()
                .pt_1()
                .border_t_1()
                .border_color(rgb(p.border))
                .flex()
                .flex_col()
                .child(
                    menu_item(
                        "switcher-new-connection",
                        IconName::Plus,
                        "New Connection…",
                        cx,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.set_explorer_switcher_open(false, window, cx);
                        this.open_form(window, cx);
                    })),
                )
                .child(
                    menu_item(
                        "switcher-import-connections",
                        IconName::Import,
                        "Import / Detect…",
                        cx,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.set_explorer_switcher_open(false, window, cx);
                        this.open_import_connections_dialog(ImportTab::Client, window, cx);
                    })),
                )
                .child(
                    menu_item(
                        "switcher-connection-hub",
                        IconName::Server,
                        "Connection Hub",
                        cx,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.set_explorer_switcher_open(false, window, cx);
                        this.open_connection_hub(cx);
                    })),
                )
                .child(
                    menu_item(
                        "switcher-pin-connections",
                        if pinned {
                            IconName::Check
                        } else {
                            IconName::PanelLeftOpen
                        },
                        "Pin list in sidebar",
                        cx,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_pin_connections(cx);
                    })),
                ),
        )
}

fn render_switcher_connection_section(
    shell: &Shell,
    p: &Palette,
    section: ConnectionSection<'_>,
    force_expand: bool,
    highlighted_idx: Option<usize>,
    cx: &Context<Shell>,
) -> Div {
    let prefix = match &section.kind {
        SectionKind::Favorites => "sw-fav",
        _ => "sw-row",
    };
    let collapsed =
        !force_expand && section.show_header && shell.is_connection_group_collapsed(&section.key);
    let count = section.items.len();

    let header_title = div()
        .px_2()
        .py_1()
        .flex()
        .items_center()
        .gap_1()
        .child(section_label(&section.title, Some(count), cx));

    let toggle_key = section.key.clone();
    div()
        .flex()
        .flex_col()
        .when(section.show_header, |d| {
            d.child(if force_expand {
                header_title.into_any_element()
            } else {
                div()
                    .id(SharedString::from(format!("sw-sec-{}", section.key)))
                    .px_2()
                    .py_1()
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_connection_group(toggle_key.clone(), cx);
                    }))
                    .child(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(10.))
                        .text_color(rgb(p.muted)),
                    )
                    .child(section_label(&section.title, Some(count), cx))
                    .into_any_element()
            })
        })
        .when(!collapsed, |d| {
            d.children(section.items.into_iter().enumerate().map(|(idx, conn)| {
                let selected = shell.state.selected_connection() == Some(conn.id.as_str());
                let is_hi = highlighted_idx == Some(idx);
                let badge = shell.state.connection_badge_count(&conn.id);
                let select_id = conn.id.clone();
                let star_id = conn.id.clone();
                let edit_id = conn.id.clone();
                let is_fav = conn.favorite;
                let group = SharedString::from(format!("{prefix}-conn-{}", conn.id));

                div()
                    .id(group.clone())
                    .group(group.clone())
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .type_role(TypeRole::Body)
                    .cursor_pointer()
                    .when(selected || is_hi, |r| r.bg(rgb(p.selected)))
                    .when(!selected && !is_hi, |r| r.hover(|s| s.bg(rgb(p.hover))))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.set_explorer_switcher_open(false, window, cx);
                        this.focus.focus(window, cx);
                        this.select_connection(select_id.clone(), cx);
                    }))
                    .child(engine_badge(conn.engine, px(16.), cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(selected, |t| {
                                t.font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text))
                            })
                            .child(conn.name.clone()),
                    )
                    .child(env_dot(conn.env_tag, cx).flex_none())
                    .when(badge > 0, |r| r.child(approval_badge(p, badge)))
                    .child(
                        div()
                            .flex_none()
                            .when(!is_fav, |r| {
                                r.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                            })
                            .child(
                                icon_button(
                                    SharedString::from(format!("{prefix}-star-{}", conn.id)),
                                    if is_fav {
                                        IconName::StarFill
                                    } else {
                                        IconName::Star
                                    },
                                    if is_fav {
                                        "Remove from Favorites"
                                    } else {
                                        "Add to Favorites"
                                    },
                                )
                                .xsmall()
                                .when(is_fav, |b| b.text_color(rgb(p.warning)))
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_favorite(star_id.clone(), cx);
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .opacity(0.)
                            .group_hover(group, |s| s.opacity(1.))
                            .child(
                                icon_button(
                                    SharedString::from(format!("{prefix}-edit-{}", conn.id)),
                                    IconName::Pencil,
                                    "Edit connection…",
                                )
                                .xsmall()
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.set_explorer_switcher_open(false, window, cx);
                                        this.open_edit_form(edit_id.clone(), window, cx);
                                    },
                                )),
                            ),
                    )
            }))
        })
}

fn render_header_menu(
    conn_id: &str,
    active_key: Option<&WorktreeKey>,
    read_only: bool,
    import_disabled: bool,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let reconnect_id = conn_id.to_string();
    let edit_id = conn_id.to_string();

    let mut d = div().w(ui_rem(MENU_WIDTH)).flex().flex_col();
    if let Some(key) = active_key {
        let (wk_nt, wk_er, wk_cmp, wk_srv, wk_imp, wk_bak, wk_rst) = (
            key.clone(),
            key.clone(),
            key.clone(),
            key.clone(),
            key.clone(),
            key.clone(),
            key.clone(),
        );
        d = d
            .child(
                menu_item("exp-menu-new-query", IconName::SquareCode, "New Query", cx).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.set_explorer_menu_open(false, cx);
                        this.open_query(cx);
                    }),
                ),
            )
            .when(!read_only, |d| {
                d.child(
                    menu_item(
                        "exp-menu-new-table",
                        IconName::TableProperties,
                        "New Table",
                        cx,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.set_explorer_menu_open(false, cx);
                        this.open_new_table(wk_nt.clone(), None, window, cx);
                    })),
                )
            })
            .child(div().my_1().h(px(1.)).bg(rgb(p.border)))
            .child(
                menu_item(
                    "exp-menu-er",
                    IconName::Network,
                    "View ER Diagram",
                    cx,
                )
                .tooltip(|window, cx| Tooltip::new(ER_DIAGRAM_HEADER_TOOLTIP).build(window, cx))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_explorer_menu_open(false, cx);
                    this.open_er_diagram(wk_er.clone(), None, window, cx);
                })),
            )
            .child(
                menu_item(
                    "exp-menu-compare",
                    IconName::GitCompare,
                    "Compare & Sync…",
                    cx,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_explorer_menu_open(false, cx);
                    this.open_compare_sync(wk_cmp.clone(), None, window, cx);
                })),
            )
            .child({
                let wk_dup = wk_srv.clone();
                menu_item(
                    "exp-menu-duplicate-db",
                    IconName::Copy,
                    "Duplicate / Transfer Tables…",
                    cx,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_explorer_menu_open(false, cx);
                    this.open_database_transfer_dialog(wk_dup.clone(), None, window, cx);
                }))
            })
            .child(
                menu_item(
                    "exp-menu-dashboard",
                    IconName::Server,
                    "Server Dashboard",
                    cx,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_explorer_menu_open(false, cx);
                    this.open_server_dashboard(wk_srv.clone(), window, cx);
                })),
            )
            .child(div().my_1().h(px(1.)).bg(rgb(p.border)))
            .when(!import_disabled, |d| {
                d.child(
                    menu_item("exp-menu-import", IconName::Upload, "Import file…", cx).on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.set_explorer_menu_open(false, cx);
                            this.start_import_picker(wk_imp.clone(), None, true, window, cx);
                        }),
                    ),
                )
            })
            .child(
                menu_item(
                    "exp-menu-backup",
                    IconName::HardDriveDownload,
                    "Backup database…",
                    cx,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_explorer_menu_open(false, cx);
                    this.open_backup_restore_dialog(
                        wk_bak.clone(),
                        BackupRestoreTab::Backup,
                        window,
                        cx,
                    );
                })),
            )
            .when(!read_only, |d| {
                d.child(
                    menu_item(
                        "exp-menu-restore",
                        IconName::HardDriveUpload,
                        "Restore database…",
                        cx,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.set_explorer_menu_open(false, cx);
                        this.open_backup_restore_dialog(
                            wk_rst.clone(),
                            BackupRestoreTab::Restore,
                            window,
                            cx,
                        );
                    })),
                )
            })
            .child(div().my_1().h(px(1.)).bg(rgb(p.border)));
    }
    d.child(
        menu_item("exp-menu-reconnect", IconName::PlugZap, "Reconnect", cx).on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                this.set_explorer_menu_open(false, cx);
                this.reconnect(reconnect_id.clone(), cx);
            },
        )),
    )
    .child(
        menu_item("exp-menu-edit-conn", IconName::Pencil, "Edit Connection…", cx).on_click(
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.set_explorer_menu_open(false, cx);
                this.open_edit_form(edit_id.clone(), window, cx);
            }),
        ),
    )
    .child(
        menu_item("exp-menu-hub", IconName::Server, "Connection Hub", cx).on_click(cx.listener(
            |this, _: &ClickEvent, _, cx| {
                this.set_explorer_menu_open(false, cx);
                this.open_connection_hub(cx);
            },
        )),
    )
}

fn pinned_connections_strip(shell: &Shell, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    let list = match &shell.connections {
        Loadable::Ready(list) => list.as_slice(),
        _ => &[],
    };
    let filter = ConnectionFilter::default();
    let sections = build_sections(list, &shell.section_view(false), &filter);
    div()
        .flex_none()
        .flex()
        .flex_col()
        .border_b_1()
        .border_color(rgb(p.border))
        .child(
            div()
                .flex()
                .items_center()
                .pl(px(12.))
                .pr_1p5()
                .pt_1()
                .pb_0p5()
                .child(section_label("Connections", Some(list.len()), cx))
                .child(div().flex_1())
                .child(
                    icon_button(
                        "unpin-connections",
                        IconName::Close,
                        "Unpin connections list",
                    )
                    .xsmall()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_pin_connections(cx);
                    })),
                ),
        )
        .child(
            div()
                .id("pinned-connection-list")
                .max_h(px(180.))
                .overflow_y_scroll()
                .pb_1()
                .children(sections.into_iter().map(|sec| {
                    render_section(shell, &p, "pin", false, sec, &filter, cx)
                })),
        )
}

// ---------------------------------------------------------------------------
// Shared connection sections & rows (Case B + Pinned Connections strip)
// ---------------------------------------------------------------------------

struct ConnRowProps<'a> {
    prefix: &'static str,
    conn: &'a ConnectionConfig,
    groups: &'a [String],
    selected: bool,
    pending_approvals: usize,
    active_tag: Option<&'a str>,
    show_tags: bool,
    /// The row starts a drag.
    draggable: bool,
    /// The row is a before/after drop target.
    reorder: bool,
    /// The row is the one being dragged.
    dimmed: bool,
    /// Insertion bar on the row's top (`true`) or bottom (`false`) edge.
    bar: Option<bool>,
}

/// A connection row being dragged in the sidebar: what the drop needs, plus the ghost's look.
#[derive(Clone)]
pub(crate) struct DraggedConnection {
    pub id: String,
    pub name: String,
    pub engine: EngineKind,
}

/// A group header being dragged in the sidebar.
#[derive(Clone)]
pub(crate) struct DraggedGroup {
    pub name: String,
}

/// Where a sidebar drag would land.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ConnDropTarget {
    /// A dragged connection: before/after a row, or into a group.
    Row(DropPos),
    /// A dragged group: before this group.
    GroupHeader(String),
    /// A dragged group: after the last group.
    GroupEnd,
}

/// The floating ghost of a dragged row or group header: row look, accent border, shadow.
fn drag_ghost(p: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .px_2()
        .py(px(4.))
        .rounded(px(7.))
        .bg(rgb(p.popover))
        .border_1()
        .border_color(rgb(p.accent))
        .shadow_lg()
        .type_role(TypeRole::Body)
        .text_color(rgb(p.text))
}

impl Render for DraggedConnection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        drag_ghost(&p)
            .child(engine_badge(self.engine, px(18.), cx))
            .child(self.name.clone())
    }
}

impl Render for DraggedGroup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        drag_ghost(&p)
            .child(
                Icon::new(IconName::FolderClosed)
                    .size(px(11.))
                    .text_color(rgb(p.muted)),
            )
            .child(self.name.clone())
    }
}

/// While a dragged connection is over the element, `target` is the drop target; leaving
/// clears it.
fn conn_drop_zone(
    target: ConnDropTarget,
    cx: &Context<Shell>,
) -> impl Fn(&DragMoveEvent<DraggedConnection>, &mut Window, &mut App) + 'static {
    cx.listener(move |this, e: &DragMoveEvent<DraggedConnection>, _, cx| {
        if e.bounds.contains(&e.event.position) {
            this.set_conn_drop(Some(target.clone()), cx);
        } else {
            this.leave_conn_drop(|t| *t == target, cx);
        }
    })
}

/// `conn_drop_zone` for a dragged group; a drop that would not move it shows nothing.
fn group_drop_zone(
    target: ConnDropTarget,
    cx: &Context<Shell>,
) -> impl Fn(&DragMoveEvent<DraggedGroup>, &mut Window, &mut App) + 'static {
    cx.listener(move |this, e: &DragMoveEvent<DraggedGroup>, _, cx| {
        if !e.bounds.contains(&e.event.position) {
            this.leave_conn_drop(|t| *t == target, cx);
            return;
        }
        let name = e.drag(cx).name.clone();
        let target = this.group_drop_moves(&name, &target).then(|| target.clone());
        this.set_conn_drop(target, cx);
    })
}

/// Dashed accent outline and 13% accent fill on a targeted group header or drop area.
fn drop_highlight<E: Styled>(el: E, p: &Palette) -> E {
    el.border_1()
        .border_dashed()
        .border_color(rgb(p.accent))
        .bg(with_alpha(p.accent, 0.13))
}

/// The 2px accent insertion line with a dot, on the top or bottom edge of its parent.
fn drop_bar(p: &Palette, top: bool) -> Div {
    div()
        .absolute()
        .left(px(4.))
        .right(px(4.))
        .h(px(2.))
        .rounded(px(2.))
        .bg(rgb(p.accent))
        .when(top, |d| d.top(px(-2.)))
        .when(!top, |d| d.bottom(px(-2.)))
        .child(
            div()
                .absolute()
                .left(px(-3.))
                .top(px(-3.))
                .size(px(8.))
                .rounded_full()
                .bg(rgb(p.accent)),
        )
}

/// Space after the last section while dragging: a group dropped here goes last, a connection
/// goes to Ungrouped. The group bar shows here only without an Ungrouped header to carry it.
fn list_drop_tail(shell: &Shell, p: &Palette, ungrouped_header: bool, cx: &Context<Shell>) -> Div {
    let into_ungrouped = ConnDropTarget::Row(DropPos::IntoGroup(None));
    let target = shell.conn_drop.as_ref();
    div()
        .relative()
        .mx(px(6.))
        .h(px(24.))
        .rounded(px(5.))
        .when(target == Some(&into_ungrouped), |d| drop_highlight(d, p))
        .when(
            !ungrouped_header && target == Some(&ConnDropTarget::GroupEnd),
            |d| d.child(drop_bar(p, true)),
        )
        .on_drag_move(conn_drop_zone(into_ungrouped, cx))
        .when(shell.can_drag_groups(cx), |d| {
            d.on_drag_move(group_drop_zone(ConnDropTarget::GroupEnd, cx))
        })
}

fn render_section(
    shell: &Shell,
    p: &Palette,
    id_scope: &'static str,
    interactive: bool,
    section: ConnectionSection<'_>,
    filter: &ConnectionFilter,
    cx: &Context<Shell>,
) -> Div {
    // The pinned strip never shows tags.
    let show_tags = interactive && shell.ui_prefs.connection_view.show_tags;
    let in_favorites = matches!(section.kind, SectionKind::Favorites);
    let collapsed = section.show_header && shell.is_connection_group_collapsed(&section.key);

    let header_id: SharedString = match &section.kind {
        SectionKind::Favorites => format!("{id_scope}-sec-fav").into(),
        SectionKind::Ungrouped => format!("{id_scope}-sec-ungrouped").into(),
        SectionKind::Group(name) => SharedString::from(format!("{id_scope}-sec-group-{name}")),
        SectionKind::Engine(_) | SectionKind::Env(_) => {
            SharedString::from(format!("{id_scope}-sec-{}", section.key))
        }
    };
    let toggle_key = section.key.clone();
    let count = section.items.len();

    let header_icon = match &section.kind {
        SectionKind::Favorites => Some((IconName::StarFill, p.warning)),
        SectionKind::Group(_) => Some((
            if collapsed {
                IconName::FolderClosed
            } else {
                IconName::FolderOpen
            },
            p.muted,
        )),
        SectionKind::Ungrouped | SectionKind::Engine(_) | SectionKind::Env(_) => None,
    };

    let group_name = match &section.kind {
        SectionKind::Group(name) if interactive && section.show_header => Some(name.clone()),
        _ => None,
    };
    let renaming = group_name.is_some()
        && shell
            .group_edit
            .as_ref()
            .is_some_and(|e| e.target.as_deref() == group_name.as_deref());

    // Drag and drop (full list only): group and Ungrouped headers take dragged connections
    // (into that group) and dragged groups (before that group / last).
    let conn_drop = if cx.has_active_drag() {
        shell.conn_drop.as_ref()
    } else {
        None
    };
    let into_target = match &section.kind {
        SectionKind::Group(name) => Some(Some(name.clone())),
        SectionKind::Ungrouped => Some(None),
        _ => None,
    }
    .filter(|_| interactive && section.show_header && shell.can_drop_into_groups(cx))
    .map(|group| ConnDropTarget::Row(DropPos::IntoGroup(group)));
    let group_target = match &section.kind {
        SectionKind::Group(name) => Some(ConnDropTarget::GroupHeader(name.clone())),
        SectionKind::Ungrouped => Some(ConnDropTarget::GroupEnd),
        _ => None,
    }
    .filter(|_| interactive && section.show_header && shell.can_drag_groups(cx));
    let header_lit = into_target.is_some() && conn_drop == into_target.as_ref();
    let header_bar = group_target.is_some() && conn_drop == group_target.as_ref();
    let drag_group = group_name.clone().filter(|_| shell.can_drag_groups(cx));

    let header = div()
        .id(header_id.clone())
        .group(header_id.clone())
        .relative()
        .flex()
        .items_center()
        .gap_1()
        .mx(px(6.))
        .mt_1()
        .px_1p5()
        .py(px(3.))
        .rounded(px(5.))
        // The 1px dashed outline replaces 1px of padding so the header keeps its size.
        .when(header_lit, |d| drop_highlight(d, p).px(px(5.)).py(px(2.)))
        .cursor_pointer()
        .when(!header_lit, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.toggle_connection_group(toggle_key.clone(), cx)
        }))
        .when_some(into_target.clone(), |d, target| {
            d.on_drag_move(conn_drop_zone(target, cx))
        })
        .when_some(group_target, |d, target| d.on_drag_move(group_drop_zone(target, cx)))
        .when_some(drag_group, |d, name| {
            let weak = cx.entity().downgrade();
            d.on_drag(DraggedGroup { name }, move |group, _, _, cx| {
                weak.update(cx, |this, cx| this.start_conn_drag(None, cx)).ok();
                cx.new(|_| group.clone())
            })
            // Drag handle: a muted glyph shown on hover, absolute in the header's left margin
            // so it takes no row width (group headers stay aligned with Favorites/Ungrouped).
            .child(
                div()
                    .absolute()
                    .left(px(-6.))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .invisible()
                    .group_hover(header_id.clone(), |s| s.visible())
                    .child("⋮⋮"),
            )
        })
        .when(header_bar, |d| d.child(drop_bar(p, true)))
        .child(
            Icon::new(if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            })
            .size(px(11.))
            .text_color(rgb(p.muted)),
        )
        .when_some(header_icon, |d, (icon, color)| {
            d.child(Icon::new(icon).size(px(11.)).text_color(rgb(color)))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .type_role(TypeRole::GroupLabel)
                .text_color(rgb(p.muted))
                .child(section.title.clone()),
        )
        .child(
            div()
                .flex_none()
                .type_role(TypeRole::Micro)
                .text_color(rgb(p.muted))
                .child(count.to_string()),
        );
    let header = match group_name.clone() {
        Some(name) => {
            let shell_weak = cx.entity().downgrade();
            header
                .context_menu(move |menu, _, _| {
                    let (rename, add, delete) =
                        (shell_weak.clone(), shell_weak.clone(), shell_weak.clone());
                    let (rename_name, add_name, delete_name) =
                        (name.clone(), name.clone(), name.clone());
                    menu.item(
                        PopupMenuItem::new("Rename…")
                            .icon(IconName::Pencil)
                            .on_click(move |_, window, cx| {
                                let name = rename_name.clone();
                                rename
                                    .update(cx, |this, cx| {
                                        this.start_group_edit(Some(name), window, cx)
                                    })
                                    .ok();
                            }),
                    )
                    .item(
                        PopupMenuItem::new("New connection in group")
                            .icon(IconName::Plus)
                            .on_click(move |_, window, cx| {
                                let name = add_name.clone();
                                add.update(cx, |this, cx| {
                                    this.open_form_in_group(name, window, cx)
                                })
                                .ok();
                            }),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new("Delete group")
                            .icon(IconName::Trash)
                            .on_click(move |_, window, cx| {
                                let name = delete_name.clone();
                                delete
                                    .update(cx, |this, cx| {
                                        this.delete_connection_group(name, window, cx)
                                    })
                                    .ok();
                            }),
                    )
                })
                .into_any_element()
        }
        None => header.into_any_element(),
    };

    div()
        .flex()
        .flex_col()
        .when(section.show_header && !renaming, |d| d.child(header))
        .when(renaming, |d| d.child(group_edit_row(shell, p)))
        .when(
            interactive && !collapsed && group_name.is_some() && count == 0,
            |d| {
                d.child(
                    div()
                        .mx(px(6.))
                        .my(px(2.))
                        .px_2()
                        .py(px(4.))
                        .rounded(px(7.))
                        .border_1()
                        .border_dashed()
                        .border_color(rgb(p.border))
                        .when(header_lit, |d| drop_highlight(d, p))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .when_some(into_target.clone(), |d, target| {
                            d.on_drag_move(conn_drop_zone(target, cx))
                        })
                        .child("Drop connections here"),
                )
            },
        )
        .when(!collapsed, |d| {
            let prefix = match (id_scope, in_favorites) {
                ("pin", true) => "pin-fav",
                ("pin", false) => "pin-row",
                (_, true) => "fav",
                (_, false) => "row",
            };
            let draggable = interactive && !in_favorites && shell.can_drop_into_groups(cx);
            let reorder = draggable && shell.can_drag_connections(cx);
            let dragged = shell.conn_dragging.as_deref().filter(|_| cx.has_active_drag());
            d.children(section.items.into_iter().map(|conn| {
                let selected = shell.state.selected_connection() == Some(conn.id.as_str());
                let badge = shell.state.connection_badge_count(&conn.id);
                let bar = match conn_drop {
                    Some(ConnDropTarget::Row(DropPos::Before(t))) if reorder && *t == conn.id => {
                        Some(true)
                    }
                    Some(ConnDropTarget::Row(DropPos::After(t))) if reorder && *t == conn.id => {
                        Some(false)
                    }
                    _ => None,
                };
                connection_row(
                    p,
                    ConnRowProps {
                        prefix,
                        conn,
                        selected,
                        pending_approvals: badge,
                        groups: &shell.connection_groups,
                        active_tag: filter.tag.as_deref(),
                        show_tags,
                        draggable,
                        reorder,
                        dimmed: draggable && dragged == Some(conn.id.as_str()),
                        bar,
                    },
                    cx,
                )
            }))
        })
}

/// The inline group-name input (new group or rename) with its error under it.
fn group_edit_row(shell: &Shell, p: &Palette) -> Div {
    let Some(edit) = shell.group_edit.as_ref() else {
        return div();
    };
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .mx(px(6.))
        .mt_1()
        .child(Input::new(&edit.input).xsmall())
        .when_some(edit.error.clone(), |d, err| {
            d.child(
                div()
                    .px_1p5()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(err),
            )
        })
}

fn connection_row(p: &Palette, props: ConnRowProps<'_>, cx: &Context<Shell>) -> impl IntoElement {
    let ConnRowProps {
        prefix,
        conn,
        groups,
        selected,
        pending_approvals,
        active_tag,
        show_tags,
        draggable,
        reorder,
        dimmed,
        bar,
    } = props;
    let id = conn.id.clone();
    let star_id = conn.id.clone();
    let row_weak = cx.entity().downgrade();
    let row_menu = connection_menu(row_weak.clone(), conn, groups.to_vec());
    let button_menu = connection_menu(row_weak, conn, groups.to_vec());
    let group = SharedString::from(format!("{prefix}-conn-{}", conn.id));
    let is_fav = conn.favorite;
    let tags = &conn.tags;
    let visible_tags = if show_tags {
        tags.len().min(MAX_VISIBLE_TAGS)
    } else {
        0
    };
    let overflow_tags = if show_tags {
        tags.len().saturating_sub(MAX_VISIBLE_TAGS)
    } else {
        0
    };

    div()
        .id(group.clone())
        .group(group.clone())
        .relative()
        .flex()
        .flex_col()
        .gap_0p5()
        .mx(px(6.))
        .my(px(1.))
        .px_2()
        .py(px(if show_tags { 6. } else { 4. }))
        .rounded(px(7.))
        .type_role(TypeRole::Body)
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .when(dimmed, |d| d.opacity(0.35))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.focus.focus(window, cx);
            this.select_connection(id.clone(), cx);
        }))
        .when(draggable, |d| {
            let weak = cx.entity().downgrade();
            let payload = DraggedConnection {
                id: conn.id.clone(),
                name: conn.name.clone(),
                engine: conn.engine,
            };
            d.on_drag(payload, move |dragged, _, _, cx| {
                weak.update(cx, |this, cx| this.start_conn_drag(Some(dragged.id.clone()), cx))
                    .ok();
                cx.new(|_| dragged.clone())
            })
        })
        .when(reorder, |d| {
            let row_id = conn.id.clone();
            d.on_drag_move(cx.listener(
                move |this, e: &DragMoveEvent<DraggedConnection>, _, cx| {
                    if !e.bounds.contains(&e.event.position) {
                        this.leave_conn_drop(
                            |t| {
                                matches!(
                                    t,
                                    ConnDropTarget::Row(DropPos::Before(x) | DropPos::After(x))
                                        if *x == row_id
                                )
                            },
                            cx,
                        );
                        return;
                    }
                    // Over its own row the drop would do nothing.
                    let target = (e.drag(cx).id != row_id).then(|| {
                        let after = e.event.position.y > e.bounds.center().y;
                        ConnDropTarget::Row(if after {
                            DropPos::After(row_id.clone())
                        } else {
                            DropPos::Before(row_id.clone())
                        })
                    });
                    this.set_conn_drop(target, cx);
                },
            ))
        })
        .when_some(bar, |d, top| d.child(drop_bar(p, top)))
        .context_menu(row_menu)
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(engine_badge(conn.engine, px(18.), cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(selected, |d| {
                            d.font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text))
                        })
                        .child(conn.name.clone()),
                )
                .child(env_dot(conn.env_tag, cx).flex_none())
                .when(pending_approvals > 0, |d| {
                    d.child(approval_badge(p, pending_approvals))
                })
                .child(
                    div()
                        .flex_none()
                        .my(px(-2.))
                        .when(!is_fav, |d| {
                            d.invisible().group_hover(group.clone(), |s| s.visible())
                        })
                        .child(
                            icon_button(
                                SharedString::from(format!("{prefix}-star-{}", conn.id)),
                                if is_fav {
                                    IconName::StarFill
                                } else {
                                    IconName::Star
                                },
                                if is_fav {
                                    "Remove from Favorites"
                                } else {
                                    "Add to Favorites"
                                },
                            )
                            .xsmall()
                            .when(is_fav, |b| b.text_color(rgb(p.warning)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.toggle_favorite(star_id.clone(), cx);
                            })),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .my(px(-2.))
                        .invisible()
                        .group_hover(group, |s| s.visible())
                        .child(
                            icon_button(
                                SharedString::from(format!("{prefix}-conn-actions-{}", conn.id)),
                                IconName::Ellipsis,
                                "Connection actions",
                            )
                            .xsmall()
                            .dropdown_menu(button_menu),
                        ),
                ),
        )
        .when(visible_tags > 0, |d| {
            d.child(
                div()
                    .pl(px(22.))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .children(tags.iter().take(visible_tags).enumerate().map(|(i, tag)| {
                        let is_active = active_tag
                            .is_some_and(|active| active.to_lowercase() == tag.to_lowercase());
                        let tag_value = tag.clone();
                        div()
                            .id(SharedString::from(format!(
                                "{prefix}-tag-{}-{i}",
                                conn.id
                            )))
                            .max_w(px(72.))
                            .truncate()
                            .px_1()
                            .py(px(0.5))
                            .rounded(px(4.))
                            .type_role(TypeRole::Micro)
                            .bg(rgb(if is_active {
                                composite(p.accent, ACCESS_PILL_ALPHA, p.sidebar)
                            } else {
                                p.hover
                            }))
                            .text_color(rgb(if is_active { p.accent } else { p.muted }))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.toggle_tag_filter(tag_value.clone(), cx);
                            }))
                            .child(tag.clone())
                    }))
                    .when(overflow_tags > 0, |d| {
                        d.child(
                            div()
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(format!("+{overflow_tags}")),
                        )
                    }),
            )
        })
}

/// The connection actions menu (right-click on a row, or its `⋯` button).
fn connection_menu(
    shell: WeakEntity<Shell>,
    conn: &ConnectionConfig,
    groups: Vec<String>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let id = conn.id.clone();
    let is_fav = conn.favorite;
    let current_group = conn.group.as_deref().and_then(manta_core::connection::normalize_group);
    let can_copy = copy_text(conn).is_some();
    move |menu, window, cx| {
        let (connect, copy, duplicate, fav, edit, delete) = (
            shell.clone(),
            shell.clone(),
            shell.clone(),
            shell.clone(),
            shell.clone(),
            shell.clone(),
        );
        let (connect_id, copy_id, duplicate_id, fav_id, edit_id, delete_id) = (
            id.clone(),
            id.clone(),
            id.clone(),
            id.clone(),
            id.clone(),
            id.clone(),
        );
        let (move_shell, move_id) = (shell.clone(), id.clone());
        let (groups, current_group) = (groups.clone(), current_group.clone());
        menu.item(
            PopupMenuItem::new("Connect")
                .icon(IconName::Play)
                .on_click(move |_, _, cx| {
                    let id = connect_id.clone();
                    connect.update(cx, |this, cx| this.select_connection(id, cx)).ok();
                }),
        )
        .item(
            PopupMenuItem::new("Copy URL")
                .icon(IconName::Copy)
                .disabled(!can_copy)
                .on_click(move |_, _, cx| {
                    copy.update(cx, |this, cx| this.copy_connection_url(&copy_id, cx))
                        .ok();
                }),
        )
        .item(
            PopupMenuItem::new("Duplicate")
                .icon(IconName::SquarePlus)
                .on_click(move |_, window, cx| {
                    let id = duplicate_id.clone();
                    duplicate
                        .update(cx, |this, cx| this.duplicate_connection(id, window, cx))
                        .ok();
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new(if is_fav {
                "Remove from Favorites"
            } else {
                "Add to Favorites"
            })
            .icon(if is_fav {
                IconName::StarOff
            } else {
                IconName::Star
            })
            .on_click(move |_, _, cx| {
                let id = fav_id.clone();
                fav.update(cx, |this, cx| this.toggle_favorite(id, cx)).ok();
            }),
        )
        .submenu_with_icon(
            Some(Icon::new(IconName::Folder)),
            "Move to group",
            window,
            cx,
            move |sub, _, _| {
                let entries = groups
                    .iter()
                    .map(|g| (g.clone(), Some(g.clone())))
                    .chain([("Ungrouped".to_string(), None)]);
                entries.fold(sub, |sub, (label, target)| {
                    let is_current = match (&target, &current_group) {
                        (Some(t), Some(c)) => t.to_lowercase() == c.to_lowercase(),
                        (None, None) => true,
                        _ => false,
                    };
                    let (shell, id) = (move_shell.clone(), move_id.clone());
                    sub.item(
                        PopupMenuItem::new(label)
                            .checked(is_current)
                            .on_click(move |_, _, cx| {
                                let (id, target) = (id.clone(), target.clone());
                                shell
                                    .update(cx, |this, cx| {
                                        this.apply_org_edit(
                                            move |conns, _| {
                                                set_connection_group(conns, &id, target.as_deref());
                                            },
                                            cx,
                                        )
                                    })
                                    .ok();
                            }),
                    )
                })
            },
        )
        .item(
            PopupMenuItem::new("Edit…")
                .icon(IconName::Pencil)
                .on_click(move |_, window, cx| {
                    let id = edit_id.clone();
                    edit.update(cx, |this, cx| this.open_edit_form(id, window, cx))
                        .ok();
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Delete…")
                .icon(IconName::Trash)
                .on_click(move |_, window, cx| {
                    let id = delete_id.clone();
                    delete
                        .update(cx, |this, cx| this.request_delete(id, window, cx))
                        .ok();
                }),
        )
    }
}

// ---------------------------------------------------------------------------
// Active database object tree (Saved Queries, Schemas/Tables/Views, Routines, Agents)
// ---------------------------------------------------------------------------

fn render_active_database_tree(
    shell: &Shell,
    conn: &ConnectionConfig,
    key: &WorktreeKey,
    tree_query: &str,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = palette(cx);
    let saved = shell.library.read(cx).data().saved(key);
    let saved_pairs: Vec<(String, String)> = saved
        .iter()
        .map(|q| (q.id.clone(), q.name.clone()))
        .collect();
    let all_groups: &[SchemaGroup] = match shell.objects.get(key) {
        Some(Loadable::Ready(groups)) => groups.as_slice(),
        _ => &[],
    };
    let all_routines: &[RoutineInfo] = match shell.routines.get(key) {
        Some(Loadable::Ready(list)) => list.as_slice(),
        _ => &[],
    };
    let live_session_ids = shell
        .state
        .worktree(key)
        .map(|wt| wt.live_agents.as_slice())
        .unwrap_or_default();
    let agent_pairs: Vec<(String, String)> = live_session_ids
        .iter()
        .filter_map(|sid| Some((sid.clone(), shell.agent_name(sid)?)))
        .collect();

    let filtered = filter_explorer_tree(
        tree_query,
        &saved_pairs,
        all_groups,
        all_routines,
        &agent_pairs,
    );

    let q_lower = tree_query.trim().to_ascii_lowercase();
    let fkey =
        manta_app::workspace_folders::worktree_folder_key(&key.connection_id, &key.database);
    let has_linked_sql_match = !q_lower.is_empty()
        && shell.linked_sql_cache.get(&fkey).is_some_and(|files| {
            files
                .iter()
                .any(|f| f.rel_path.to_ascii_lowercase().contains(&q_lower))
        });
    let has_table_folder_match = !q_lower.is_empty()
        && shell
            .ui_prefs
            .table_folders
            .get(&fkey)
            .is_some_and(|folders| {
                folders.iter().any(|(name, objs)| {
                    name.to_ascii_lowercase().contains(&q_lower)
                        || objs.iter().any(|o| o.to_ascii_lowercase().contains(&q_lower))
                })
            });

    if filtered.query_active
        && matches!(shell.objects.get(key), Some(Loadable::Ready(_)))
        && filtered.saved_query_ids.is_empty()
        && filtered.schemas.is_empty()
        && filtered.routines.is_empty()
        && filtered.agent_session_ids.is_empty()
        && !has_linked_sql_match
        && !has_table_folder_match
    {
        return div()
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
                    .child("No matching items"),
            )
            .child(
                ghost_button("clear-explorer-tree-filter", "Clear filter", None)
                    .xsmall()
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.tree_filter
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        cx.notify();
                    })),
            )
            .into_any_element();
    }

    div()
        .id("explorer-object-tree")
        .flex_1()
        .overflow_y_scroll()
        .pb_2()
        .child(saved_queries(shell, key, &filtered, cx))
        .child(linked_sql_folder_section(shell, key, tree_query, cx))
        .child(table_folders_section(shell, key, tree_query, cx))
        .child(object_tree(
            shell,
            conn,
            key,
            all_groups,
            all_routines,
            &filtered,
            cx,
        ))
        .child(live_agents(shell, key, agent_pairs.len(), &filtered, cx))
        .into_any_element()
}

fn row(depth: usize) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .mx(px(6.))
        .pl(px(8. + INDENT * depth as f32))
        .pr_2()
        .py_1()
        .rounded(px(7.))
        .type_role(TypeRole::Body)
}

fn section_count_heading(
    collapse_key: String,
    collapsed: bool,
    depth: usize,
    text: &str,
    shown: usize,
    total: usize,
    query_active: bool,
    action: Option<Button>,
    cx: &Context<Shell>,
) -> Stateful<Div> {
    let p = palette(cx);
    let label = if query_active && shown != total {
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .type_role(TypeRole::GroupLabel)
            .text_color(rgb(p.muted))
            .child(text.to_uppercase())
            .child(
                div()
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.text))
                    .bg(with_alpha(p.muted, COUNT_CHIP_ALPHA))
                    .rounded(px(7.0))
                    .px_1()
                    .child(format!("{shown}/{total}")),
            )
    } else {
        section_label(text, Some(total), cx)
    };
    let toggle_key = collapse_key.clone();
    div()
        .id(SharedString::from(format!("tree-sec-{collapse_key}")))
        .flex()
        .items_center()
        .gap_1()
        .mt_2()
        .mx(px(6.))
        .pl(px(8. + INDENT * depth as f32))
        .pr_2()
        .py(px(3.))
        .rounded(px(6.))
        .when(!query_active, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_tree_node(toggle_key.clone(), cx);
                }))
        })
        .child(
            Icon::new(if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            })
            .size(px(11.))
            .text_color(rgb(p.muted)),
        )
        .child(label)
        .child(div().flex_1())
        .children(action)
}

fn live_agents(
    shell: &Shell,
    key: &WorktreeKey,
    total: usize,
    filtered: &FilteredExplorer,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let rows: Vec<_> = filtered
        .agent_session_ids
        .iter()
        .filter_map(|session_id| {
            let agent = shell.agents.get(session_id)?;
            let name = shell.agent_name(session_id)?;
            let target = session_id.clone();
            let running = agent.exit.is_none();
            Some(
                row(0)
                    .id(SharedString::from(format!("live-agent-{session_id}")))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.focus_agent(&target, window, cx);
                    }))
                    .child(
                        Icon::new(agent_icon(&agent.id))
                            .size(px(13.))
                            .text_color(rgb(
                                if agent.id == AgentId::BuiltIn(BuiltInAgent::ClaudeCode) {
                                    p.accent
                                } else {
                                    p.muted
                                },
                            )),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(
                        div()
                            .flex_none()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(if running { p.success } else { p.muted }))
                            .child(if running { "● running" } else { "exited" }),
                    ),
            )
        })
        .collect();
    if rows.is_empty() {
        return div();
    }
    let collapse_key = format!("agents:{}", key.as_slug());
    let collapsed = !filtered.query_active && shell.is_tree_node_collapsed(&collapse_key);
    div()
        .child(section_count_heading(
            collapse_key,
            collapsed,
            0,
            "Agents",
            rows.len(),
            total,
            filtered.query_active,
            None,
            cx,
        ))
        .when(!collapsed, |d| d.children(rows))
}

fn saved_queries(
    shell: &Shell,
    key: &WorktreeKey,
    filtered: &FilteredExplorer,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let saved = shell.library.read(cx).data().saved(key);
    if saved.is_empty() {
        return div();
    }
    let keep: HashSet<&str> = filtered.saved_query_ids.iter().map(String::as_str).collect();
    let total = saved.len();
    let rows: Vec<_> = saved
        .iter()
        .filter(|q| keep.contains(q.id.as_str()))
        .map(|query| {
            let slug = format!("{}-{}", key.as_slug(), query.id);
            let asking = shell
                .saved_delete
                .as_ref()
                .is_some_and(|(k, id)| k == key && *id == query.id);
            let row = row(0)
                .id(SharedString::from(format!("saved-{slug}")))
                .group("saved-row")
                .child(
                    Icon::new(IconName::FileCode)
                        .size(px(13.))
                        .text_color(rgb(p.muted)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(query.name.clone()),
                );
            if asking {
                let (yes, no) = (key.clone(), query.id.clone());
                return row
                    .bg(rgb(p.hover))
                    .child(
                        div()
                            .flex_none()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.danger))
                            .child("Delete?"),
                    )
                    .child(
                        Button::new(SharedString::from(format!("saved-delete-yes-{slug}")))
                            .label("Yes")
                            .xsmall()
                            .danger()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.delete_saved_query(&yes, &no, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("saved-delete-no-{slug}")))
                            .label("No")
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.ask_delete_saved(None, cx)
                            })),
                    );
            }
            let (open_key, open_id) = (key.clone(), query.id.clone());
            let ask = Some((key.clone(), query.id.clone()));
            row.cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.open_saved_query(&open_key, &open_id, cx);
                }))
                .child(
                    div()
                        .flex_none()
                        .invisible()
                        .group_hover("saved-row", |s| s.visible())
                        .child(
                            icon_button(
                                SharedString::from(format!("saved-delete-{slug}")),
                                IconName::Trash,
                                "Delete saved query",
                            )
                            .xsmall()
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.ask_delete_saved(ask.clone(), cx);
                                },
                            )),
                        ),
                )
        })
        .collect();
    if rows.is_empty() {
        return div();
    }
    let collapse_key = format!("saved:{}", key.as_slug());
    let collapsed = !filtered.query_active && shell.is_tree_node_collapsed(&collapse_key);
    div()
        .child(section_count_heading(
            collapse_key,
            collapsed,
            0,
            "Saved queries",
            rows.len(),
            total,
            filtered.query_active,
            None,
            cx,
        ))
        .when(!collapsed, |d| d.children(rows))
}

struct KindTotals {
    objects: HashMap<(Option<String>, String), usize>,
    routines: HashMap<(Option<String>, manta_core::driver::RoutineKind), usize>,
}

fn total_kind_counts(groups: &[SchemaGroup], routines: &[RoutineInfo]) -> KindTotals {
    let mut objects = HashMap::new();
    for g in groups {
        for k in &g.kinds {
            objects.insert((g.schema.clone(), k.kind.clone()), k.objects.len());
        }
    }
    let mut routine_map = HashMap::new();
    for (schema, list) in group_routines(routines) {
        for rg in list {
            routine_map.insert((schema.clone(), rg.kind), rg.items.len());
        }
    }
    KindTotals {
        objects,
        routines: routine_map,
    }
}

fn object_tree(
    shell: &Shell,
    conn: &ConnectionConfig,
    key: &WorktreeKey,
    all_groups: &[SchemaGroup],
    all_routines: &[RoutineInfo],
    filtered: &FilteredExplorer,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let read_only = conn.access_mode == AccessMode::ReadOnly;
    let engine = conn.engine;
    let totals = total_kind_counts(all_groups, all_routines);

    let tree = match shell.objects.get(key) {
        None | Some(Loadable::Loading) => {
            row(0).text_color(rgb(p.muted)).child("Loading objects…")
        }
        Some(Loadable::Failed(err)) => {
            let target = key.clone();
            div()
                .pl(px(14.))
                .pr_3()
                .py_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(err.to_string()),
                )
                .child(retry_button(
                    format!("retry-objects-{}", key.as_slug()),
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.reconnect(target.connection_id.clone(), cx);
                    }),
                ))
        }
        Some(Loadable::Ready(groups)) if groups.is_empty() && all_routines.is_empty() => {
            let empty = row(0)
                .text_color(rgb(p.muted))
                .child(div().flex_1().min_w_0().truncate().child("No tables or views"));
            if !read_only {
                let target = key.clone();
                empty.child(
                    icon_button(
                        SharedString::from(format!("new-table-empty-{}", key.as_slug())),
                        IconName::Plus,
                        "New table",
                    )
                    .xsmall()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.focus.focus(window, cx);
                        this.open_new_table(target.clone(), None, window, cx);
                    })),
                )
            } else {
                empty
            }
        }
        Some(Loadable::Ready(_)) => {
            let all_schemas: Vec<SchemaGroup> = tree_schemas(all_groups, all_routines)
                .into_iter()
                .map(|schema| SchemaGroup {
                    schema,
                    kinds: Vec::new(),
                })
                .collect();
            let with_schema = shows_schema_level(&key.database, &all_schemas);
            let visible_schemas = tree_schemas(&filtered.schemas, &filtered.routines);
            let mut routine_groups = group_routines(&filtered.routines);
            let active_object = shell
                .state
                .worktree(key)
                .and_then(|wt| wt.active_tab.and_then(|id| wt.tabs.iter().find(|t| t.id == id)))
                .and_then(|tab| match &tab.kind {
                    TabKind::Table { object, .. } | TabKind::Schema { object } => {
                        Some(object.as_str())
                    }
                    _ => None,
                });

            div().children(visible_schemas.into_iter().map(|schema| {
                let empty_group = SchemaGroup {
                    schema: schema.clone(),
                    kinds: Vec::new(),
                };
                let group = filtered
                    .schemas
                    .iter()
                    .find(|g| g.schema == schema)
                    .unwrap_or(&empty_group);
                let routines = routine_groups.remove(&schema).unwrap_or_default();
                schema_group(
                    SchemaGroupCtx {
                        shell,
                        key,
                        engine,
                        read_only,
                        group,
                        routines,
                        with_schema,
                        query_active: filtered.query_active,
                        active_object,
                        object_totals: &totals.objects,
                        routine_totals: &totals.routines,
                    },
                    cx,
                )
            }))
        }
    };

    match (shell.objects.get(key), shell.routines.get(key)) {
        (Some(Loadable::Ready(_)), Some(Loadable::Failed(err))) => tree.child(
            row(0)
                .text_color(rgb(p.muted))
                .child(format!("Couldn't load routines: {err}")),
        ),
        _ => tree,
    }
}

fn kind_icon(kind: &str) -> IconName {
    if kind.contains("view") {
        IconName::Eye
    } else {
        IconName::Table
    }
}

struct SchemaGroupCtx<'a> {
    shell: &'a Shell,
    key: &'a WorktreeKey,
    engine: EngineKind,
    read_only: bool,
    group: &'a SchemaGroup,
    routines: Vec<RoutineGroup>,
    with_schema: bool,
    query_active: bool,
    active_object: Option<&'a str>,
    object_totals: &'a HashMap<(Option<String>, String), usize>,
    routine_totals: &'a HashMap<(Option<String>, manta_core::driver::RoutineKind), usize>,
}

fn schema_group(ctx: SchemaGroupCtx<'_>, cx: &Context<Shell>) -> Div {
    let SchemaGroupCtx {
        shell,
        key,
        engine,
        read_only,
        group,
        routines,
        with_schema,
        query_active,
        active_object,
        object_totals,
        routine_totals,
    } = ctx;
    let p = palette(cx);
    let weak_shell = cx.entity().downgrade();
    let (header, depth, schema_collapsed) = match &group.schema {
        Some(schema) if with_schema => {
            let collapse_key = format!("schema:{}:{schema}", key.as_slug());
            let collapsed = !query_active && shell.is_tree_node_collapsed(&collapse_key);
            let toggle_key = collapse_key;
            let has_context_menu = !matches!(engine, EngineKind::Redis | EngineKind::MongoDb);
            let schema_row = row(0)
                .id(SharedString::from(format!(
                    "schema-{}-{schema}",
                    key.as_slug()
                )))
                .gap_1p5()
                .when(!query_active || has_context_menu, |r| {
                    r.hover(|s| s.bg(rgb(p.hover)))
                })
                .when(!query_active, |r| {
                    r.cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_tree_node(toggle_key.clone(), cx);
                        }))
                })
                .child(
                    Icon::new(if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    })
                    .size(px(11.))
                    .text_color(rgb(p.muted)),
                )
                .child(
                    Icon::new(IconName::Layers)
                        .size(px(13.))
                        .text_color(rgb(p.muted)),
                )
                .child(div().flex_1().min_w_0().truncate().child(schema.clone()));
            let header = if has_context_menu {
                let weak_er = weak_shell.clone();
                let wk_er = key.clone();
                let sc_er = schema.clone();
                schema_row
                    .context_menu(move |menu, _, _| {
                        let weak_er = weak_er.clone();
                        let wk_er = wk_er.clone();
                        let sc_er = sc_er.clone();
                        let weak_compare = weak_er.clone();
                        let wk_compare = wk_er.clone();
                        let sc_compare = sc_er.clone();
                        let weak_dup = weak_er.clone();
                        let wk_dup = wk_er.clone();
                        let sc_dup = sc_er.clone();
                        menu.item(
                            PopupMenuItem::new("View ER Diagram")
                                .icon(IconName::Network)
                                .on_click(move |_, window, cx| {
                                    weak_er
                                        .update(cx, |this, cx| {
                                            this.focus.focus(window, cx);
                                            this.open_er_diagram(
                                                wk_er.clone(),
                                                Some(sc_er.clone()),
                                                window,
                                                cx,
                                            );
                                        })
                                        .ok();
                                }),
                        )
                        .item(
                            PopupMenuItem::new("Compare & Sync…")
                                .icon(IconName::GitCompare)
                                .on_click(move |_, window, cx| {
                                    weak_compare
                                        .update(cx, |this, cx| {
                                            this.focus.focus(window, cx);
                                            this.open_compare_sync(
                                                wk_compare.clone(),
                                                Some(sc_compare.clone()),
                                                window,
                                                cx,
                                            );
                                        })
                                        .ok();
                                }),
                        )
                        .item(
                            PopupMenuItem::new("Duplicate / Transfer Tables…")
                                .icon(IconName::Copy)
                                .on_click(move |_, window, cx| {
                                    weak_dup
                                        .update(cx, |this, cx| {
                                            this.focus.focus(window, cx);
                                            this.open_database_transfer_dialog(
                                                wk_dup.clone(),
                                                Some(sc_dup.clone()),
                                                window,
                                                cx,
                                            );
                                        })
                                        .ok();
                                }),
                        )
                    })
                    .into_any_element()
            } else {
                schema_row.into_any_element()
            };
            (Some(header), 1, collapsed)
        }
        _ => (None, 0, false),
    };

    let schema_key = group.schema.as_deref().unwrap_or("");
    div()
        .children(header)
        .when(!schema_collapsed, |d| {
            d.children(group.kinds.iter().map(|kind| {
                let icon = kind_icon(&kind.kind);
                let is_table = kind.kind == "table";
                let total = object_totals
                    .get(&(group.schema.clone(), kind.kind.clone()))
                    .copied()
                    .unwrap_or(kind.objects.len());
                let new_table_btn = (is_table && !read_only).then(|| {
                    let target = key.clone();
                    let schema = group.schema.clone();
                    let schema_slug = schema.as_deref().unwrap_or("default");
                    icon_button(
                        SharedString::from(format!("new-table-{}-{schema_slug}", key.as_slug())),
                        IconName::Plus,
                        "New table",
                    )
                    .xsmall()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.focus.focus(window, cx);
                        this.open_new_table(target.clone(), schema.clone(), window, cx);
                    }))
                });
                let collapse_key = format!("kind:{}:{schema_key}:{}", key.as_slug(), kind.kind);
                let collapsed = !query_active && shell.is_tree_node_collapsed(&collapse_key);
                div()
                    .child(section_count_heading(
                        collapse_key,
                        collapsed,
                        depth,
                        &kind_heading(&kind.kind),
                        kind.objects.len(),
                        total,
                        query_active,
                        new_table_btn,
                        cx,
                    ))
                    .when(!collapsed, |d| {
                        d.children(kind.objects.iter().map(|name| {
                            let object = object_ref(engine, group.schema.as_deref(), name);
                            let menu_object = object.clone();
                            let target = key.clone();
                            let is_active = active_object == Some(object.as_str());
                            row(depth)
                                .id(SharedString::from(format!(
                                    "object-{}-{object}",
                                    key.as_slug()
                                )))
                                .cursor_pointer()
                                .when(is_active, |r| r.bg(rgb(p.selected)))
                                .when(!is_active, |r| r.hover(|s| s.bg(rgb(p.hover))))
                                .child(
                                    Icon::new(icon).size(px(13.)).text_color(rgb(if is_active {
                                        p.accent
                                    } else {
                                        p.muted
                                    })),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .when(is_active, |d| {
                                            d.font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(p.text))
                                        })
                                        .child(name.clone()),
                                )
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.focus.focus(window, cx);
                                    this.open_object(&target, object.clone(), cx);
                                }))
                                .context_menu(object_context_menu(
                                    weak_shell.clone(),
                                    ObjectMenuCtx {
                                        key: key.clone(),
                                        engine,
                                        object: menu_object,
                                        open_icon: icon,
                                        is_table,
                                        read_only,
                                    },
                                ))
                                .into_any_element()
                        }))
                    })
            }))
            .children(routines.into_iter().map(|g| {
                let icon = routine_icon(g.kind);
                let total = routine_totals
                    .get(&(group.schema.clone(), g.kind))
                    .copied()
                    .unwrap_or(g.items.len());
                let collapse_key =
                    format!("routine:{}:{schema_key}:{}", key.as_slug(), g.kind.as_str());
                let collapsed = !query_active && shell.is_tree_node_collapsed(&collapse_key);
                div()
                    .child(section_count_heading(
                        collapse_key,
                        collapsed,
                        depth,
                        &kind_heading(g.kind.as_str()),
                        g.items.len(),
                        total,
                        query_active,
                        None,
                        cx,
                    ))
                    .when(!collapsed, |d| {
                        d.children(
                            g.items
                                .into_iter()
                                .map(|r| routine_row(&weak_shell, key, depth, icon, r, cx)),
                        )
                    })
            }))
        })
}

fn routine_row(
    shell: &WeakEntity<Shell>,
    key: &WorktreeKey,
    depth: usize,
    icon: IconName,
    routine: RoutineInfo,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = palette(cx);
    let suffix = match (&routine.signature, &routine.table) {
        (Some(sig), _) if !sig.is_empty() => Some(format!("({sig})")),
        (_, Some(table)) => Some(format!(" on {table}")),
        _ => None,
    };
    let target = key.clone();
    let open = routine.clone();
    row(depth)
        .id(SharedString::from(format!(
            "routine-{}-{routine:?}",
            key.as_slug()
        )))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)))
        .child(Icon::new(icon).size(px(13.)).text_color(rgb(p.muted)))
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .child(div().min_w_0().truncate().child(routine.name.clone()))
                .when_some(suffix, |d, suffix| {
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(p.muted))
                            .child(suffix),
                    )
                }),
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.focus.focus(window, cx);
            this.open_routine(&target, open.clone(), cx);
        }))
        .context_menu(routine_context_menu(
            shell.clone(),
            key.clone(),
            routine,
            icon,
        ))
        .into_any_element()
}

fn routine_context_menu(
    shell: WeakEntity<Shell>,
    key: WorktreeKey,
    routine: RoutineInfo,
    open_icon: IconName,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let (shell_open, key_open, r_open) = (shell.clone(), key.clone(), routine.clone());
        let (shell_query, key_query, r_query) = (shell.clone(), key.clone(), routine.clone());
        let (shell_ddl, key_ddl, r_ddl) = (shell.clone(), key.clone(), routine.clone());
        let name = routine.display_name();
        menu.item(
            PopupMenuItem::new("Open")
                .icon(open_icon)
                .on_click(move |_, window, cx| {
                    shell_open
                        .update(cx, |this, cx| {
                            this.focus.focus(window, cx);
                            this.open_routine(&key_open, r_open.clone(), cx);
                        })
                        .ok();
                }),
        )
        .item(
            PopupMenuItem::new("Open in Query")
                .icon(IconName::SquareCode)
                .on_click(move |_, _, cx| {
                    shell_query
                        .update(cx, |this, cx| {
                            let key = key_query.clone();
                            this.with_routine_ddl(
                                &key_query,
                                r_query.clone(),
                                move |this, ddl, cx| {
                                    this.open_query_with(&key, ddl, None, None, cx)
                                },
                                cx,
                            );
                        })
                        .ok();
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Copy name")
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                }),
        )
        .item(
            PopupMenuItem::new("Copy DDL")
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    shell_ddl
                        .update(cx, |this, cx| {
                            this.with_routine_ddl(
                                &key_ddl,
                                r_ddl.clone(),
                                |_, ddl, cx| cx.write_to_clipboard(ClipboardItem::new_string(ddl)),
                                cx,
                            );
                        })
                        .ok();
                }),
        )
    }
}

struct ObjectMenuCtx {
    key: WorktreeKey,
    engine: EngineKind,
    object: String,
    open_icon: IconName,
    is_table: bool,
    read_only: bool,
}

fn object_context_menu(
    shell: WeakEntity<Shell>,
    ctx: ObjectMenuCtx,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, cx| {
        let ObjectMenuCtx {
            key,
            engine,
            object,
            open_icon,
            is_table,
            read_only,
        } = &ctx;
        let (shell_open, key_open, obj_open) = (shell.clone(), key.clone(), object.clone());
        let (shell_struct, key_struct, obj_struct) = (shell.clone(), key.clone(), object.clone());
        let (shell_query, key_query, obj_query) = (shell.clone(), key.clone(), object.clone());
        let engine = *engine;

        let mut menu = menu
            .item(
                PopupMenuItem::new("Open Data")
                    .icon(*open_icon)
                    .on_click(move |_, window, cx| {
                        shell_open
                            .update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.open_object(&key_open, obj_open.clone(), cx);
                            })
                            .ok();
                    }),
            )
            .item(
                PopupMenuItem::new("Open Structure")
                    .icon(IconName::TableProperties)
                    .on_click(move |_, window, cx| {
                        shell_struct
                            .update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.open_object_structure(
                                    key_struct.clone(),
                                    obj_struct.clone(),
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    }),
            )
            .item(
                PopupMenuItem::new("New Query")
                    .icon(IconName::SquareCode)
                    .on_click(move |_, _, cx| {
                        shell_query
                            .update(cx, |this, cx| {
                                let (schema, name) = split_object_ref(engine, &obj_query);
                                let qualified = quote_qualified(engine, schema, name);
                                let sql = format!("SELECT * FROM {qualified} LIMIT 100;\n");
                                this.open_query_with(&key_query, sql, None, None, cx);
                            })
                            .ok();
                    }),
            );
        if *is_table {
            let (shell_exp, key_exp, obj_exp) = (shell.clone(), key.clone(), object.clone());
            let (shell_imp, key_imp, obj_imp) = (shell.clone(), key.clone(), object.clone());
            menu = menu
                .separator()
                .item(
                    PopupMenuItem::new("Export Table…")
                        .icon(IconName::Download)
                        .on_click(move |_, window, cx| {
                            shell_exp
                                .update(cx, |this, cx| {
                                    this.export_table(
                                        key_exp.clone(),
                                        obj_exp.clone(),
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                )
                .item(
                    PopupMenuItem::new("Import data…")
                        .icon(IconName::Upload)
                        .disabled(*read_only)
                        .on_click(move |_, window, cx| {
                            shell_imp
                                .update(cx, |this, cx| {
                                    this.start_import_picker(
                                        key_imp.clone(),
                                        Some(obj_imp.clone()),
                                        false,
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                )
                .item({
                    let (shell_cp, key_cp, obj_cp) = (shell.clone(), key.clone(), object.clone());
                    PopupMenuItem::new("Copy table to…")
                        .icon(IconName::ArrowLeftRight)
                        .on_click(move |_, window, cx| {
                            shell_cp
                                .update(cx, |this, cx| {
                                    this.open_transfer_dialog(
                                        key_cp.clone(),
                                        obj_cp.clone(),
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                        })
                })
                .separator();
            let fkey = manta_app::workspace_folders::worktree_folder_key(
                &key.connection_id,
                &key.database,
            );
            let existing_folders: Vec<String> = shell
                .upgrade()
                .and_then(|s| s.read(cx).ui_prefs.table_folders.get(&fkey).cloned())
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            let in_any_folder = shell
                .upgrade()
                .and_then(|s| s.read(cx).ui_prefs.table_folders.get(&fkey).cloned())
                .is_some_and(|m| m.values().any(|objs| objs.iter().any(|o| o == object)));
            let mut folder_choices: Vec<String> = existing_folders;
            for preset in ["Core", "Analytics", "Archive"] {
                if !folder_choices.iter().any(|f| f == preset) {
                    folder_choices.push(preset.to_string());
                }
            }
            for folder in folder_choices {
                let (shell_f, key_f, obj_f) = (shell.clone(), key.clone(), object.clone());
                let label = format!("Folder: {folder}");
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .icon(IconName::Folder)
                        .on_click(move |_, _, cx| {
                            shell_f
                                .update(cx, |this, cx| {
                                    this.assign_table_folder(
                                        &key_f,
                                        folder.clone(),
                                        obj_f.clone(),
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                );
            }
            {
                let (shell_nf, key_nf, obj_nf) = (shell.clone(), key.clone(), object.clone());
                menu = menu.item(
                    PopupMenuItem::new("New folder…")
                        .icon(IconName::Plus)
                        .on_click(move |_, window, cx| {
                            shell_nf
                                .update(cx, |this, cx| {
                                    this.start_new_table_folder(
                                        key_nf.clone(),
                                        obj_nf.clone(),
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                );
            }
            if in_any_folder {
                let (shell_rm, key_rm, obj_rm) = (shell.clone(), key.clone(), object.clone());
                menu = menu.item(
                    PopupMenuItem::new("Remove from folder")
                        .icon(IconName::FolderOpen)
                        .on_click(move |_, _, cx| {
                            shell_rm
                                .update(cx, |this, cx| {
                                    this.remove_table_folder_object(&key_rm, obj_rm.clone(), cx);
                                })
                                .ok();
                        }),
                );
            }
            menu = menu.separator();
            for (label, icon, kind) in [
                ("Rename table…", IconName::Pencil, TableOpKind::Rename),
                ("Truncate table…", IconName::Eraser, TableOpKind::Truncate),
                ("Drop table…", IconName::Trash, TableOpKind::Drop),
            ] {
                let (shell_op, key_op, obj_op) = (shell.clone(), key.clone(), object.clone());
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .icon(icon)
                        .disabled(*read_only)
                        .on_click(move |_, window, cx| {
                            shell_op
                                .update(cx, |this, cx| {
                                    this.open_table_op(
                                        kind,
                                        key_op.clone(),
                                        obj_op.clone(),
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                        }),
                );
            }
        }
        menu
    }
}

fn linked_sql_folder_section(
    shell: &Shell,
    key: &WorktreeKey,
    tree_query: &str,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let fkey =
        manta_app::workspace_folders::worktree_folder_key(&key.connection_id, &key.database);
    let Some(root) = shell.ui_prefs.linked_sql_folders.get(&fkey) else {
        if !tree_query.trim().is_empty() {
            return div();
        }
        let link_key = key.clone();
        return div().px_3().pt_1().child(
            ghost_button("explorer-link-sql-folder", "Link SQL folder…", Some(IconName::Folder))
                .xsmall()
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.link_sql_folder_picker(link_key.clone(), window, cx);
                })),
        );
    };

    let folder_title = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("SQL Folder");
    let q = tree_query.trim().to_ascii_lowercase();
    let files = shell
        .linked_sql_cache
        .get(&fkey)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let visible: Vec<_> = files
        .iter()
        .filter(|f| q.is_empty() || f.rel_path.to_ascii_lowercase().contains(&q))
        .collect();
    if !q.is_empty() && visible.is_empty() {
        return div();
    }

    let has_new_sql_input = shell
        .new_sql_input
        .as_ref()
        .is_some_and(|(k, _, _)| k == key);
    let force_expand = !q.is_empty() || has_new_sql_input;
    let collapse_key = format!("linked-sql:{}", key.as_slug());
    let collapsed = !force_expand && shell.is_tree_node_collapsed(&collapse_key);
    let toggle_key = collapse_key;
    let new_key = key.clone();
    let refresh_key = key.clone();
    let unlink_key = key.clone();
    let header = div()
        .id(SharedString::from(format!("linked-sql-sec-{}", key.as_slug())))
        .flex()
        .items_center()
        .mt_2()
        .mx(px(6.))
        .pl(px(8.))
        .pr_2()
        .py(px(3.))
        .rounded(px(6.))
        .gap_1()
        .when(!force_expand, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_tree_node(toggle_key.clone(), cx);
                }))
        })
        .child(
            Icon::new(if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            })
            .size(px(11.))
            .text_color(rgb(p.muted)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(section_label(&format!("SQL · {folder_title}"), Some(visible.len()), cx)),
        )
        .child(
            icon_button("linked-sql-new", IconName::Plus, "New .sql file")
                .xsmall()
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.start_new_linked_sql_file(new_key.clone(), window, cx);
                })),
        )
        .child(
            icon_button(
                "linked-sql-refresh",
                IconName::RefreshCw,
                "Refresh linked SQL folder",
            )
            .xsmall()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.refresh_linked_sql_folder(&refresh_key, cx);
            })),
        )
        .child(
            icon_button("linked-sql-unlink", IconName::Close, "Unlink SQL folder")
                .xsmall()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.unlink_sql_folder(&unlink_key, cx);
                })),
        );

    let new_sql_row = shell
        .new_sql_input
        .as_ref()
        .filter(|(k, _, _)| k == key)
        .map(|(_, input, _)| {
            div()
                .px_3()
                .py_1()
                .flex()
                .items_center()
                .gap_1()
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                    if ev.keystroke.key.eq_ignore_ascii_case("escape") {
                        this.cancel_new_linked_sql_file(cx);
                        cx.stop_propagation();
                    }
                }))
                .child(div().flex_1().min_w_0().child(Input::new(input).small()))
                .child(
                    icon_button("linked-sql-new-ok", IconName::Check, "Create")
                        .xsmall()
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.confirm_new_linked_sql_file(window, cx);
                        })),
                )
                .child(
                    icon_button("linked-sql-new-cancel", IconName::Close, "Cancel")
                        .xsmall()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.cancel_new_linked_sql_file(cx);
                        })),
                )
        });

    let rows: Vec<_> = visible
        .into_iter()
        .enumerate()
        .map(|(idx, f)| {
            let open_key = key.clone();
            let open_path = f.abs_path.clone();
            let status_color = match f.git_status {
                Some(manta_app::workspace_folders::GitFileStatus::Modified) => p.warning,
                Some(
                    manta_app::workspace_folders::GitFileStatus::Added
                    | manta_app::workspace_folders::GitFileStatus::Untracked,
                ) => p.success,
                Some(manta_app::workspace_folders::GitFileStatus::Deleted) => p.danger,
                None => p.muted,
            };
            row(0)
                .id(SharedString::from(format!("linked-sql-{idx}")))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.open_linked_sql_file(&open_key, open_path.clone(), cx);
                }))
                .child(
                    Icon::new(IconName::SquareCode)
                        .size(px(13.))
                        .text_color(rgb(p.muted)),
                )
                .child(div().flex_1().min_w_0().truncate().child(f.rel_path.clone()))
                .when_some(f.git_status, |d, st| {
                    d.child(
                        div()
                            .flex_none()
                            .type_role(TypeRole::Micro)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(status_color))
                            .child(st.badge()),
                    )
                })
        })
        .collect();

    div()
        .child(header)
        .when(!collapsed, |d| {
            d.children(new_sql_row)
                .when(rows.is_empty(), |d| {
                    d.child(
                        row(0)
                            .text_color(rgb(p.muted))
                            .child("No .sql files in folder"),
                    )
                })
                .children(rows)
        })
}

fn table_folders_section(
    shell: &Shell,
    key: &WorktreeKey,
    tree_query: &str,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let fkey =
        manta_app::workspace_folders::worktree_folder_key(&key.connection_id, &key.database);
    let new_folder_row = shell
        .new_folder_input
        .as_ref()
        .filter(|(k, _, _, _)| k == key)
        .map(|(_, obj, input, _)| {
            div()
                .px_3()
                .py_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .truncate()
                        .child(format!("New folder for {obj}:")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                            if ev.keystroke.key.eq_ignore_ascii_case("escape") {
                                this.cancel_new_table_folder(cx);
                                cx.stop_propagation();
                            }
                        }))
                        .child(div().flex_1().min_w_0().child(Input::new(input).small()))
                        .child(
                            icon_button("new-folder-ok", IconName::Check, "Create")
                                .xsmall()
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.confirm_new_table_folder(window, cx);
                                })),
                        )
                        .child(
                            icon_button("new-folder-cancel", IconName::Close, "Cancel")
                                .xsmall()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.cancel_new_table_folder(cx);
                                })),
                        ),
                )
        });

    let Some(folders) = shell.ui_prefs.table_folders.get(&fkey) else {
        return div().children(new_folder_row);
    };
    if folders.is_empty() && new_folder_row.is_none() {
        return div();
    }
    let q = tree_query.trim().to_ascii_lowercase();
    let mut blocks = Vec::new();
    for (folder_name, objects) in folders {
        let matched: Vec<&String> = objects
            .iter()
            .filter(|o| {
                q.is_empty()
                    || o.to_ascii_lowercase().contains(&q)
                    || folder_name.to_ascii_lowercase().contains(&q)
            })
            .collect();
        if matched.is_empty() {
            continue;
        }
        let del_key = key.clone();
        let del_folder = folder_name.clone();
        let is_confirming = shell
            .confirm_delete_folder
            .as_ref()
            .is_some_and(|(k, f)| k == key && f == folder_name);
        let non_empty = !objects.is_empty();
        let folder_collapse_key = format!("folder:{}:{folder_name}", key.as_slug());
        let folder_collapsed = q.is_empty() && shell.is_tree_node_collapsed(&folder_collapse_key);
        let toggle_folder_key = folder_collapse_key;
        let header = row(0)
            .id(SharedString::from(format!("table-folder-{folder_name}")))
            .gap_1p5()
            .when(q.is_empty(), |r| {
                r.cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_tree_node(toggle_folder_key.clone(), cx);
                    }))
            })
            .child(
                Icon::new(if folder_collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(px(11.))
                .text_color(rgb(p.muted)),
            )
            .child(
                Icon::new(IconName::Folder)
                    .size(px(13.))
                    .text_color(rgb(p.accent)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(folder_name.clone()),
            )
            .when(is_confirming, |d| {
                let k2 = del_key.clone();
                let f2 = del_folder.clone();
                d.child(
                    ghost_button(
                        SharedString::from(format!("confirm-del-folder-{folder_name}")),
                        "Delete?",
                        None,
                    )
                    .xsmall()
                    .text_color(rgb(p.danger))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.delete_table_folder(&k2, f2.clone(), cx);
                    })),
                )
            })
            .when(!is_confirming, |d| {
                let k2 = del_key.clone();
                let f2 = del_folder.clone();
                d.child(
                    icon_button(
                        SharedString::from(format!("del-table-folder-{folder_name}")),
                        IconName::Close,
                        "Delete virtual folder",
                    )
                    .xsmall()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        if non_empty {
                            this.confirm_delete_folder = Some((k2.clone(), f2.clone()));
                            cx.notify();
                        } else {
                            this.delete_table_folder(&k2, f2.clone(), cx);
                        }
                    })),
                )
            });

        let obj_rows: Vec<_> = matched
            .into_iter()
            .enumerate()
            .map(|(i, obj)| {
                let open_key = key.clone();
                let open_obj = obj.clone();
                let rm_key = key.clone();
                let rm_obj = obj.clone();
                let group = SharedString::from(format!("folder-obj-grp-{folder_name}-{i}"));
                let shell_weak = cx.entity().downgrade();
                let ctx_key = key.clone();
                let ctx_obj = obj.clone();
                row(1)
                    .id(SharedString::from(format!(
                        "folder-obj-{folder_name}-{i}"
                    )))
                    .group(group.clone())
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.focus.focus(window, cx);
                        this.open_object(&open_key, open_obj.clone(), cx);
                    }))
                    .context_menu(move |menu, _, _| {
                        let sw = shell_weak.clone();
                        let ck = ctx_key.clone();
                        let co = ctx_obj.clone();
                        menu.item(
                            PopupMenuItem::new("Remove from folder")
                                .icon(IconName::FolderOpen)
                                .on_click(move |_, _, cx| {
                                    sw.update(cx, |this, cx| {
                                        this.remove_table_folder_object(&ck, co.clone(), cx);
                                    })
                                    .ok();
                                }),
                        )
                    })
                    .child(
                        Icon::new(IconName::Table)
                            .size(px(12.))
                            .text_color(rgb(p.muted)),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(obj.clone()))
                    .child(
                        div()
                            .flex_none()
                            .invisible()
                            .group_hover(group, |s| s.visible())
                            .child(
                                icon_button(
                                    SharedString::from(format!("rm-folder-obj-{folder_name}-{i}")),
                                    IconName::Close,
                                    "Remove from folder",
                                )
                                .xsmall()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.remove_table_folder_object(&rm_key, rm_obj.clone(), cx);
                                })),
                            ),
                    )
            })
            .collect();

        blocks.push(
            div()
                .child(header)
                .when(!folder_collapsed, |d| d.children(obj_rows)),
        );
    }

    if blocks.is_empty() && new_folder_row.is_none() {
        return div();
    }
    let query_active = !q.is_empty();
    let collapse_key = format!("folders:{}", key.as_slug());
    let collapsed =
        !query_active && new_folder_row.is_none() && shell.is_tree_node_collapsed(&collapse_key);
    div()
        .child(section_count_heading(
            collapse_key,
            collapsed,
            0,
            "Folders",
            blocks.len(),
            folders.len(),
            query_active,
            None,
            cx,
        ))
        .children(new_folder_row)
        .when(!collapsed, |d| d.children(blocks))
}

fn retry_button(
    id: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    ghost_button(SharedString::from(id), "Retry", Some(IconName::RefreshCw)).on_click(on_click)
}

/// Inline error for a failed database list, with the SSH host-key prompt when applicable.
fn database_error(id: &str, err: &LoadError, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    let box_ = div()
        .px_3()
        .py_3()
        .flex()
        .flex_col()
        .gap_2()
        .type_role(TypeRole::Secondary);
    let retry = {
        let id = id.to_string();
        retry_button(
            format!("explorer-retry-databases-{id}"),
            cx.listener(move |this, _: &ClickEvent, _, cx| this.reconnect(id.clone(), cx)),
        )
    };
    match err {
        LoadError::HostKeyUnknown {
            host,
            port,
            fingerprint,
            public_key_openssh,
        } => {
            let trust = {
                let (id, host, key) = (id.to_string(), host.clone(), public_key_openssh.clone());
                let port = *port;
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.trust_host_key(id.clone(), host.clone(), port, key.clone(), cx)
                })
            };
            let cancel = {
                let id = id.to_string();
                cx.listener(move |this, _: &ClickEvent, _, cx| this.cancel_host_key(id.clone(), cx))
            };
            box_.child(
                div()
                    .type_role(TypeRole::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("First connection to SSH host {host}:{port}")),
            )
            .child(
                div()
                    .text_color(rgb(p.muted))
                    .child("Its host key is not known yet. Check that this fingerprint matches the server before trusting it:"),
            )
            .child(div().font_family(mono_font(cx)).child(fingerprint.clone()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("explorer-trust-host-key")
                            .label("Trust and connect")
                            .small()
                            .primary()
                            .on_click(trust),
                    )
                    .child(
                        Button::new("explorer-cancel-host-key")
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(cancel),
                    ),
            )
        }
        LoadError::HostKeyMismatch {
            host,
            port,
            fingerprint,
        } => box_
            .child(
                div()
                    .type_role(TypeRole::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.warning))
                    .child(format!("SSH host key changed for {host}:{port}")),
            )
            .child(div().text_color(rgb(p.muted)).child(
                "The server's host key does not match the one on record. This can happen after \
                 a server reinstall or when a host has several keys — verify the fingerprint \
                 with your administrator.",
            ))
            .child(div().font_family(mono_font(cx)).child(fingerprint.clone()))
            .child(retry),
        LoadError::Other(msg) => box_
            .child(div().text_color(rgb(p.danger)).child(msg.clone()))
            .child(retry),
    }
}

/// Sidebar View options menu: group by, sort, group order, tags and favorites filter.
fn connection_view_menu(
    menu: PopupMenu,
    this: &WeakEntity<Shell>,
    cur: ConnectionViewPrefs,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    // One checked item that applies `change` to the shared prefs.
    fn item(
        label: &'static str,
        checked: bool,
        disabled: bool,
        this: &WeakEntity<Shell>,
        change: impl Fn(&mut ConnectionViewPrefs) + 'static,
    ) -> PopupMenuItem {
        let this = this.clone();
        PopupMenuItem::new(label)
            .checked(checked)
            .disabled(disabled)
            .on_click(move |_, _, cx| {
                this.update(cx, |shell, cx| shell.set_connection_view(&change, cx))
                    .ok();
            })
    }
    let by_group = cur.group_by == GroupBy::Group;
    let mut menu = menu.label("Group by");
    for (label, g) in [
        ("None", GroupBy::None),
        ("Group", GroupBy::Group),
        ("Engine", GroupBy::Engine),
        ("Environment", GroupBy::Env),
    ] {
        menu = menu.item(item(label, cur.group_by == g, false, this, move |v| v.group_by = g));
    }
    let sort_this = this.clone();
    let order_this = this.clone();
    menu.submenu("Sort by", window, cx, move |sub, _, _| {
        sub.item(item("Manual", cur.sort_by == SortBy::Manual, false, &sort_this, |v| {
            v.sort_by = SortBy::Manual
        }))
        .item(item("Name A–Z", cur.sort_by == SortBy::Name, false, &sort_this, |v| {
            v.sort_by = SortBy::Name
        }))
    })
    .submenu("Group order", window, cx, move |sub, _, _| {
        sub.item(item(
            "Manual",
            cur.group_order == GroupOrder::Manual,
            !by_group,
            &order_this,
            |v| v.group_order = GroupOrder::Manual,
        ))
        .item(item(
            "Name A–Z",
            cur.group_order == GroupOrder::Name,
            !by_group,
            &order_this,
            |v| v.group_order = GroupOrder::Name,
        ))
    })
    .separator()
    .item(item("Show tags", cur.show_tags, false, this, |v| {
        v.show_tags = !v.show_tags
    }))
    .item(item("Favorites only", cur.favorites_only, false, this, |v| {
        v.favorites_only = !v.favorites_only
    }))
}
