//! The sidebar's Connections list pieces: sections with Favorites, Groups and Ungrouped,
//! connection rows with drag and drop, 1-click star toggle and `⋯` / right-click menus, the View
//! options menu, the active database's actions menu, and the connect error / SSH host-key prompt.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, tooltip_sized};

use gpui_kit::assets::IconName;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::input::Input;
use manta_app::ui::menu::{ContextMenuExt as _, DropdownMenuExt as _, Menu, MenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_org::{
    DropPos, FAVORITES_SECTION_KEY, RowChips, SectionKind, row_chips, set_connection_group,
};
use manta_app::connection_url::copy_text;
use manta_app::explorer::{ConnStatus, LoadError, conn_status};
use manta_app::ui::chrome::{TypeStyleExt, ui_rem};
use manta_app::ui::components::{
    engine_badge, ghost_button, icon_button,
};
use manta_app::ui::theme_runtime::{mono_font, palette, ui_scale_factor, with_alpha};
use manta_app::ui::tokens::{Palette, ROW_HEIGHT, SUB_ROW_HEIGHT, TypeRole};
use manta_core::connection::{ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::DataModel;

use super::Shell;
use super::database_panel::{INDENT, in_db};
use super::db_tree_view::{match_label, tree_chevron};
use crate::views::backup_restore_dialog::BackupRestoreTab;


/// `⚠ N`: approvals waiting in a database or connection that is not currently active.
pub(crate) fn approval_badge(p: &Palette, count: usize) -> Div {
    div()
        .flex_none()
        .type_role(TypeRole::Micro)
        .text_color(rgb(p.warning))
        .child(format!("⚠ {count}"))
}

type ShellAction = Box<dyn Fn(&mut Shell, &mut Window, &mut Context<Shell>)>;

/// A database's actions menu (its row's `⋯` or right-click); every action but Refresh selects
/// the database first.
pub(super) fn render_header_menu(
    shell: WeakEntity<Shell>,
    conn_id: String,
    key: WorktreeKey,
    engine: EngineKind,
    read_only: bool,
    import_disabled: bool,
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
    move |menu, _, cx| {
        let spec = engine.spec();
        let features = spec.features;
        // One item that runs `act` on the shell once `key` is the active database.
        let item = |label: &'static str,
                    icon: IconName,
                    act: ShellAction| {
            let (shell, key) = (shell.clone(), key.clone());
            MenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| {
                    in_db(&shell, &key, cx, |this, cx| act(this, window, cx));
                })
        };
        let k = || key.clone();
        let (k_nt, k_er, k_cmp, k_dup, k_srv, k_imp, k_bak, k_rst, k_link) =
            (k(), k(), k(), k(), k(), k(), k(), k(), k());
        let (refresh_shell, k_refresh) = (shell.clone(), k());
        let (reconnect_id, edit_id) = (conn_id.clone(), conn_id.clone());
        let mut menu = menu.item(item(
            tr("New Query"),
            IconName::SquareCode,
            Box::new(|this, _, cx| this.open_query(cx)),
        ));
        if !read_only && features.supports_ddl_editor {
            menu = menu.item(item(
                tr("New Table"),
                IconName::TableProperties,
                Box::new(move |this, window, cx| this.open_new_table(k_nt.clone(), None, window, cx)),
            ));
        } else if !read_only && spec.data_model == DataModel::Document {
            let k_nc = k();
            menu = menu.item(item(
                tr("New Collection…"),
                IconName::Plus,
                Box::new(move |this, window, cx| {
                    this.open_new_collection_modal(k_nc.clone(), window, cx)
                }),
            ));
        }

        let show_er = spec.data_model == DataModel::Tabular;
        let show_compare = features.supports_schema_sync || features.supports_row_sync;
        let show_transfer = features.supports_transfer;
        let show_dashboard = features.supports_sessions || features.supports_maintenance;
        if show_er || show_compare || show_transfer || show_dashboard {
            menu = menu.separator();
            if show_er {
                menu = menu.item(item(
                    tr("View ER Diagram"),
                    IconName::Network,
                    Box::new(move |this, window, cx| {
                        this.open_er_diagram(k_er.clone(), None, window, cx)
                    }),
                ));
            }
            if show_compare {
                menu = menu.item(item(
                    if manta_app::license::is_pro(cx) {
                        tr("Compare & Sync…")
                    } else {
                        tr("Compare & Sync… · Pro")
                    },
                    IconName::GitCompare,
                    Box::new(move |this, window, cx| {
                        this.open_compare_sync(k_cmp.clone(), None, window, cx)
                    }),
                ));
            }
            if show_transfer {
                menu = menu.item(item(
                    tr("Duplicate / Transfer Tables…"),
                    IconName::Copy,
                    Box::new(move |this, window, cx| {
                        this.open_database_transfer_dialog(k_dup.clone(), None, window, cx)
                    }),
                ));
            }
            if show_dashboard {
                menu = menu.item(item(
                    tr("Server Dashboard"),
                    IconName::Server,
                    Box::new(move |this, window, cx| {
                        this.open_server_dashboard(k_srv.clone(), window, cx)
                    }),
                ));
            }
        }

        let show_import = !import_disabled && features.supports_sql_import;
        let show_backup = features.supports_backup_restore;
        let show_restore = !read_only && features.supports_backup_restore;
        if show_import || show_backup || show_restore {
            menu = menu.separator();
            if show_import {
                menu = menu.item(item(
                    tr("Import file…"),
                    IconName::Upload,
                    Box::new(move |this, window, cx| {
                        this.start_import_picker(k_imp.clone(), None, true, window, cx)
                    }),
                ));
            }
            if show_backup {
                menu = menu.item(item(
                    tr("Backup database…"),
                    IconName::HardDriveDownload,
                    Box::new(move |this, window, cx| {
                        this.open_backup_restore_dialog(
                            k_bak.clone(),
                            BackupRestoreTab::Backup,
                            window,
                            cx,
                        )
                    }),
                ));
            }
            if show_restore {
                menu = menu.item(item(
                    tr("Restore database…"),
                    IconName::HardDriveUpload,
                    Box::new(move |this, window, cx| {
                        this.open_backup_restore_dialog(
                            k_rst.clone(),
                            BackupRestoreTab::Restore,
                            window,
                            cx,
                        )
                    }),
                ));
            }
        }
        if spec.data_model == DataModel::KeyValue {
            let k_flush = k();
            let flush = item(
                tr("Flush Database…"),
                IconName::Trash,
                Box::new(move |this, window, cx| this.open_flush(k_flush.clone(), window, cx)),
            );
            menu = menu.separator().item(flush.disabled(read_only));
        }
        menu.separator()
            .item(item(
                tr("Link SQL folder…"),
                IconName::Folder,
                Box::new(move |this, window, cx| {
                    this.link_sql_folder_picker(k_link.clone(), window, cx)
                }),
            ))
            .item(
                MenuItem::new(tr("Refresh"))
                    .icon(IconName::RefreshCw)
                    .on_click(move |_, _, cx| {
                        let key = k_refresh.clone();
                        refresh_shell
                            .update(cx, |this, cx| this.refresh_database(key, cx))
                            .ok();
                    }),
            )
            .separator()
            .item(item(
                tr("Reconnect"),
                IconName::PlugZap,
                Box::new(move |this, _, cx| this.reconnect(reconnect_id.clone(), cx)),
            ))
            .item(item(
                tr("Edit Connection…"),
                IconName::Pencil,
                Box::new(move |this, window, cx| this.open_edit_form(edit_id.clone(), window, cx)),
            ))
            .item(item(
                tr("Connection Hub"),
                IconName::Server,
                Box::new(|this, _, cx| this.open_connection_hub(cx)),
            ))
    }
}

// ---------------------------------------------------------------------------
// Shared connection sections & rows
// ---------------------------------------------------------------------------

pub(super) struct ConnRowProps<'a> {
    prefix: &'static str,
    conn: &'a ConnectionConfig,
    /// The tree filter; its match in the name is highlighted.
    query: &'a str,
    /// Sidebar section the row is listed in; its tree row id is `{section}|{conn id}`.
    section: String,
    /// Tree depth (indent).
    depth: usize,
    /// Chevron state; `None` draws an empty chevron column.
    open: Option<bool>,
    groups: &'a [String],
    /// On the selection path: full-strength name.
    selected: bool,
    /// The deepest visible row of the selection path: the fill (`selection_fill`).
    filled: bool,
    pending_approvals: usize,
    /// The row starts a drag.
    draggable: bool,
    /// The row is a before/after drop target.
    reorder: bool,
    /// The row is the one being dragged.
    dimmed: bool,
    /// Insertion bar on the row's top (`true`) or bottom (`false`) edge.
    bar: Option<bool>,
    /// Connection state shown by the trailing status mark.
    status: ConnStatus,
    /// Group / tag chips after the name.
    chips: RowChips,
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
        .corner_md()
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
        .corner_sm()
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
pub(super) fn list_drop_tail(shell: &Shell, p: &Palette, ungrouped_header: bool, cx: &Context<Shell>) -> Div {
    let into_ungrouped = ConnDropTarget::Row(DropPos::IntoGroup(None));
    let target = shell.conn_drop.as_ref();
    div()
        .relative()
        .mx(px(6.))
        .h(px(24.))
        .corner_sm()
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

/// A section's header (or its group-rename input) and, under an open empty group, the drop
/// hint.
pub(super) fn section_header(
    shell: &Shell,
    p: &Palette,
    kind: &SectionKind,
    key: &str,
    title: &str,
    count: usize,
    cx: &Context<Shell>,
) -> Div {
    let collapsed = shell.is_connection_group_collapsed(key);

    let header_id: SharedString = match kind {
        SectionKind::Favorites => "conn-sec-fav".into(),
        SectionKind::Ungrouped => "conn-sec-ungrouped".into(),
        SectionKind::Group(name) => SharedString::from(format!("conn-sec-group-{name}")),
        SectionKind::Engine(_) | SectionKind::Tag(_) => {
            SharedString::from(format!("conn-sec-{key}"))
        }
    };
    let toggle_key = key.to_string();

    let header_icon = match kind {
        SectionKind::Favorites => Some((IconName::StarFill, p.warning)),
        SectionKind::Group(_) => Some((
            if collapsed {
                IconName::FolderClosed
            } else {
                IconName::FolderOpen
            },
            p.muted,
        )),
        SectionKind::Tag(_) => Some((IconName::Tag, p.muted)),
        SectionKind::Ungrouped | SectionKind::Engine(_) => None,
    };

    let group_name = match kind {
        SectionKind::Group(name) => Some(name.clone()),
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
    let into_target = match kind {
        SectionKind::Group(name) => Some(Some(name.clone())),
        SectionKind::Ungrouped => Some(None),
        _ => None,
    }
    .filter(|_| shell.can_drop_into_groups(cx))
    .map(|group| ConnDropTarget::Row(DropPos::IntoGroup(group)));
    let group_target = match kind {
        SectionKind::Group(name) => Some(ConnDropTarget::GroupHeader(name.clone())),
        SectionKind::Ungrouped => Some(ConnDropTarget::GroupEnd),
        _ => None,
    }
    .filter(|_| shell.can_drag_groups(cx));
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
        .h(ui_rem(SUB_ROW_HEIGHT))
        .px_2()
        .corner_sm()
        // The 1px dashed outline replaces 1px of padding so the header keeps its size.
        .when(header_lit, |d| drop_highlight(d, p).px(px(7.)))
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
                .child(title.to_string()),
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
                        MenuItem::new(tr("Rename…"))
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
                        MenuItem::new(tr("New connection in group"))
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
                        MenuItem::new(tr("Delete group"))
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
        .when(!renaming, |d| d.child(header))
        .when(renaming, |d| d.child(group_edit_row(shell, p)))
        .when(
            !collapsed && group_name.is_some() && count == 0,
            |d| {
                d.child(
                    div()
                        .mx(px(6.))
                        .my(px(2.))
                        .px_2()
                        .py(px(4.))
                        .corner_md()
                        .border_1()
                        .border_dashed()
                        .border_color(rgb(p.border))
                        .when(header_lit, |d| drop_highlight(d, p))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .when_some(into_target.clone(), |d, target| {
                            d.on_drag_move(conn_drop_zone(target, cx))
                        })
                        .child(tr("Drop connections here")),
                )
            },
        )
}

/// One connection row of section `section_key` at tree `depth`, with its drag and drop.
pub(super) fn section_connection_row(
    shell: &Shell,
    p: &Palette,
    section_key: &str,
    conn: &ConnectionConfig,
    depth: usize,
    open: Option<bool>,
    cx: &Context<Shell>,
) -> AnyElement {
    let in_favorites = section_key == FAVORITES_SECTION_KEY;
    let section_kind = shell
        .tree_sections
        .get(section_key)
        .map_or(SectionKind::Ungrouped, |(kind, _)| kind.clone());
    let view = shell.ui_prefs.connection_view;
    let conn_drop = if cx.has_active_drag() {
        shell.conn_drop.as_ref()
    } else {
        None
    };
    let prefix = if in_favorites { "fav" } else { "row" };
    let draggable = !in_favorites && shell.can_drop_into_groups(cx);
    let reorder = draggable && shell.can_drag_connections(cx);
    let dragged = shell.conn_dragging.as_deref().filter(|_| cx.has_active_drag());
    let selected = shell.state.selected_connection() == Some(conn.id.as_str());
    let filled = shell.tree_fill.contains(&format!("{section_key}|{}", conn.id));
    let badge = shell.state.connection_badge_count(&conn.id);
    let query = shell.conn_filter.read(cx).value().to_string();
    let bar = match conn_drop {
        Some(ConnDropTarget::Row(DropPos::Before(t))) if reorder && *t == conn.id => Some(true),
        Some(ConnDropTarget::Row(DropPos::After(t))) if reorder && *t == conn.id => Some(false),
        _ => None,
    };
    connection_row(
        p,
        ConnRowProps {
            prefix,
            conn,
            query: &query,
            section: section_key.to_string(),
            depth,
            open,
            selected,
            filled,
            pending_approvals: badge,
            groups: &shell.connection_groups,
            draggable,
            reorder,
            dimmed: draggable && dragged == Some(conn.id.as_str()),
            bar,
            status: conn_status(shell.databases.get(&conn.id)),
            chips: row_chips(conn, &section_kind, view.show_group, view.show_tags),
        },
        cx,
    )
    .into_any_element()
}

/// The inline group-name input (new group or rename) with its error under it.
pub(super) fn group_edit_row(shell: &Shell, p: &Palette) -> Div {
    let Some(edit) = shell.group_edit.as_ref() else {
        return div();
    };
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .mx(px(6.))
        .mt_1()
        .child(Input::new(&edit.input).manta_input(InputSize::Regular))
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

pub(super) fn connection_row(p: &Palette, props: ConnRowProps<'_>, cx: &Context<Shell>) -> impl IntoElement {
    let ConnRowProps {
        prefix,
        conn,
        query,
        section,
        depth,
        open,
        groups,
        selected,
        filled,
        pending_approvals,
        draggable,
        reorder,
        dimmed,
        bar,
        status,
        chips,
    } = props;
    let id = conn.id.clone();
    let star_id = conn.id.clone();
    let row_weak = cx.entity().downgrade();
    let row_menu = connection_menu(row_weak.clone(), conn, section.clone(), groups.to_vec());
    let button_menu = connection_menu(row_weak, conn, section.clone(), groups.to_vec());
    let group = SharedString::from(format!("{prefix}-conn-{}", conn.id));
    let is_fav = conn.favorite;
    let (chevron_section, chevron_conn) = (section.clone(), conn.id.clone());
    let chevron = tree_chevron(open, palette(cx).muted)
        .id(SharedString::from(format!("{prefix}-chevron-{}", conn.id)))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.press_tree_chevron(&format!("{chevron_section}|{chevron_conn}"), cx);
        }));

    div()
        .id(group.clone())
        .group(group.clone())
        .relative()
        .flex()
        .items_center()
        .h(ui_rem(ROW_HEIGHT))
        .mx(ui_rem(6.))
        .pl(ui_rem(8. + INDENT * depth as f32))
        .pr(ui_rem(8.))
        .corner_md()
        .type_role(TypeRole::Body)
        .cursor_pointer()
        .when(filled, |d| d.bg(rgb(p.selected)))
        .when(!filled, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .when(dimmed, |d| d.opacity(0.35))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.tree_focus.focus(window, cx);
            this.press_connection(&section, id.clone(), cx);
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
                .w_full()
                .flex()
                .items_center()
                .gap(ui_rem(9.))
                .child(div().flex_none().mr(ui_rem(-3.)).child(chevron))
                .child(engine_badge(conn.engine, px(15. * ui_scale_factor(cx)), cx))
                .child(
                    // Short names stay short (chips sit right after); chips are capped below.
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(if selected { p.text } else { p.muted }))
                        .child(match_label(&conn.name, query, p)),
                )
                .when(chips != RowChips::default(), |d| {
                    let more_id = SharedString::from(format!("{prefix}-more-{}", conn.id));
                    d.child(row_chip_list(p, chips, more_id))
                })
                // The first trailing item takes `ml_auto`, pushing the rest right with no extra gap.
                .when(pending_approvals > 0, |d| {
                    d.child(approval_badge(p, pending_approvals).ml_auto())
                })
                .child(
                    div()
                        .flex_none()
                        .when(pending_approvals == 0, |d| d.ml_auto())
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
                                    tr("Remove from Favorites")
                                } else {
                                    tr("Add to Favorites")
                                },
                            )
                            .size(ButtonSize::IconSm)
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
                                tr("Connection actions"),
                            )
                            .size(ButtonSize::IconSm)
                            .dropdown_menu(button_menu),
                        ),
                )
                .child(status_mark(
                    p,
                    status,
                    SharedString::from(format!("{prefix}-status-{}", conn.id)),
                )),
        )
}

/// Group chip (folder icon), up to two tag chips, then `+N` with the rest in its tooltip.
fn row_chip_list(p: &Palette, chips: RowChips, more_id: SharedString) -> Div {
    let label = |text: String| div().min_w_0().truncate().child(text);
    let chip = || {
        div()
            .flex_none()
            .max_w(ui_rem(84.))
            .h(ui_rem(16.))
            .px(ui_rem(5.))
            .flex()
            .items_center()
            .corner_sm()
            .type_role(TypeRole::Micro)
            .text_color(rgb(p.muted))
    };
    div()
        .flex()
        .flex_shrink(1.)
        .min_w_0()
        .max_w(relative(0.55))
        .overflow_hidden()
        .gap(px(3.))
        .when_some(chips.group, |d, g| {
            d.child(
                chip()
                    .gap(px(3.))
                    .bg(with_alpha(p.accent, 0.14))
                    .child(Icon::new(IconName::Folder).size(px(10.)).flex_none())
                    .child(label(g)),
            )
        })
        .children(
            chips
                .tags
                .into_iter()
                .map(|t| chip().bg(with_alpha(p.muted, 0.14)).child(label(t))),
        )
        .when(!chips.more.is_empty(), |d| {
            let tip = SharedString::from(chips.more.join(", "));
            d.child(
                chip()
                    .px(ui_rem(2.))
                    .child(format!("+{}", chips.more.len()))
                    .id(more_id)
                    .tooltip(move |window, cx| {
                        tooltip_sized(Tooltip::new(tip.clone())).build(window, cx)
                    }),
            )
        })
}

/// Trailing connection-state mark: hollow / filled dot, or a connecting / error glyph.
pub(super) fn status_mark(p: &Palette, status: ConnStatus, id: SharedString) -> Stateful<Div> {
    let dot = || div().size(ui_rem(7.)).rounded_full();
    let icon = |name: IconName, color: u32| Icon::new(name).size(px(12.)).text_color(rgb(color));
    let tip = status.tooltip();
    div()
        .id(id)
        .flex_none()
        .w(ui_rem(14.))
        .flex()
        .justify_center()
        .items_center()
        .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tip)).build(window, cx))
        .map(|d| match status {
            ConnStatus::NotConnected => d.child(dot().border(px(1.3)).border_color(rgb(p.muted))),
            ConnStatus::Connecting => d.child(icon(IconName::RefreshCw, p.accent)),
            ConnStatus::Connected => d.child(dot().bg(rgb(p.success))),
            ConnStatus::HostKey => d.child(icon(IconName::KeyRound, p.danger)),
            ConnStatus::Error => d.child(icon(IconName::CircleAlert, p.danger)),
        })
}

/// The connection actions menu (right-click on a row, or its `⋯` button).
pub(super) fn connection_menu(
    shell: WeakEntity<Shell>,
    conn: &ConnectionConfig,
    section: String,
    groups: Vec<String>,
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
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
        let (reconnect, reconnect_id) = (shell.clone(), id.clone());
        let connect_section = section.clone();
        let (groups, current_group) = (groups.clone(), current_group.clone());
        menu.item(
            MenuItem::new(tr("Connect"))
                .icon(IconName::Play)
                .on_click(move |_, _, cx| {
                    let id = connect_id.clone();
                    connect
                        .update(cx, |this, cx| this.click_connection(&connect_section, id, cx))
                        .ok();
                }),
        )
        .item(
            MenuItem::new(tr("Reconnect"))
                .icon(IconName::PlugZap)
                .on_click(move |_, _, cx| {
                    let id = reconnect_id.clone();
                    reconnect.update(cx, |this, cx| this.reconnect(id, cx)).ok();
                }),
        )
        .item(
            MenuItem::new(tr("Copy URL"))
                .icon(IconName::Copy)
                .disabled(!can_copy)
                .on_click(move |_, _, cx| {
                    copy.update(cx, |this, cx| this.copy_connection_url(&copy_id, cx))
                        .ok();
                }),
        )
        .item(
            MenuItem::new(tr("Duplicate"))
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
            MenuItem::new(if is_fav {
                tr("Remove from Favorites")
            } else {
                tr("Add to Favorites")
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
            tr("Move to group"),
            window,
            cx,
            move |sub, _, _| {
                let entries = groups
                    .iter()
                    .map(|g| (g.clone(), Some(g.clone())))
                    .chain([(tr("Ungrouped").to_string(), None)]);
                entries.fold(sub, |sub, (label, target)| {
                    let is_current = match (&target, &current_group) {
                        (Some(t), Some(c)) => t.to_lowercase() == c.to_lowercase(),
                        (None, None) => true,
                        _ => false,
                    };
                    let (shell, id) = (move_shell.clone(), move_id.clone());
                    sub.item(
                        MenuItem::new(label)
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
            MenuItem::new(tr("Edit…"))
                .icon(IconName::Pencil)
                .on_click(move |_, window, cx| {
                    let id = edit_id.clone();
                    edit.update(cx, |this, cx| this.open_edit_form(id, window, cx))
                        .ok();
                }),
        )
        .separator()
        .item(
            MenuItem::new(tr("Delete…"))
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

pub(super) fn retry_button(
    id: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> MantaButton {
    ghost_button(SharedString::from(id), tr("Retry"), Some(IconName::RefreshCw)).on_click(on_click)
}

/// Inline error for a failed database list, with the SSH host-key prompt when applicable.
pub(super) fn database_error(
    prefix: &str,
    id: &str,
    err: &LoadError,
    cx: &Context<Shell>,
) -> Div {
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
            format!("{prefix}-retry-databases-{id}"),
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
                    .child(trf!("First connection to SSH host {host}:{port}", host = host, port = port)),
            )
            .child(
                div()
                    .text_color(rgb(p.muted))
                    .child(tr("Its host key is not known yet. Check that this fingerprint matches the server before trusting it:")),
            )
            .child(div().font_family(mono_font(cx)).child(fingerprint.clone()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        MantaButton::new(SharedString::from(format!("{prefix}-trust-host-key-{id}")))
                            .label(tr("Trust and connect"))
                            .primary()
                            .on_click(trust),
                    )
                    .child(
                        MantaButton::new(SharedString::from(format!("{prefix}-cancel-host-key-{id}")))
                            .label(tr("Cancel"))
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
                    .child(trf!("SSH host key changed for {host}:{port}", host = host, port = port)),
            )
            .child(div().text_color(rgb(p.muted)).child(
                tr("The server's host key does not match the one on record. This can happen after \
                 a server reinstall or when a host has several keys — verify the fingerprint \
                 with your administrator."),
            ))
            .child(div().font_family(mono_font(cx)).child(fingerprint.clone()))
            .child(retry),
        LoadError::Other(msg) => box_
            .child(div().text_color(rgb(p.danger)).child(msg.clone()))
            .child(retry),
    }
}

