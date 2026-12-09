//! The sidebar's Connections list pieces: sections with Favorites, Groups and Ungrouped,
//! connection rows with drag and drop, 1-click star toggle and `⋯` / right-click menus, the View
//! options menu, the active database's actions menu, and the connect error / SSH host-key prompt.

use manta_app::ui::chrome::CornerExt as _;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_org::{
    ConnectionFilter, ConnectionSection, DropPos, GroupBy, GroupOrder, SectionKind, SortBy,
    set_connection_group,
};
use manta_app::connection_url::copy_text;
use manta_app::ui::prefs::ConnectionViewPrefs;
use manta_app::explorer::{LoadError, Loadable};
use manta_app::ui::chrome::TypeStyleExt;
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, composite, engine_badge, env_dot, ghost_button, icon_button,
};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::{Palette, TypeRole, canvas_color};
use manta_core::connection::{ConnectionConfig, EngineKind, WorktreeKey};

use super::Shell;
use crate::views::backup_restore_dialog::BackupRestoreTab;

const MAX_VISIBLE_TAGS: usize = 3;

/// `⚠ N`: approvals waiting in a database or connection that is not currently active.
pub(crate) fn approval_badge(p: &Palette, count: usize) -> Div {
    div()
        .flex_none()
        .type_role(TypeRole::Micro)
        .text_color(rgb(p.warning))
        .child(format!("⚠ {count}"))
}

type ShellAction = Box<dyn Fn(&mut Shell, &mut Window, &mut Context<Shell>)>;

/// The active database's actions menu (its sidebar row's `⋯` or right-click).
pub(super) fn render_header_menu(
    shell: WeakEntity<Shell>,
    conn_id: String,
    key: WorktreeKey,
    read_only: bool,
    import_disabled: bool,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        // One item that runs `act` on the shell.
        let item = |label: &'static str,
                    icon: IconName,
                    act: ShellAction| {
            let shell = shell.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .on_click(move |_, window, cx| {
                    shell.update(cx, |this, cx| act(this, window, cx)).ok();
                })
        };
        let k = || key.clone();
        let (k_nt, k_er, k_cmp, k_dup, k_srv, k_imp, k_bak, k_rst) =
            (k(), k(), k(), k(), k(), k(), k(), k());
        let (reconnect_id, edit_id) = (conn_id.clone(), conn_id.clone());
        let mut menu = menu.item(item(
            "New Query",
            IconName::SquareCode,
            Box::new(|this, _, cx| this.open_query(cx)),
        ));
        if !read_only {
            menu = menu.item(item(
                "New Table",
                IconName::TableProperties,
                Box::new(move |this, window, cx| this.open_new_table(k_nt.clone(), None, window, cx)),
            ));
        }
        menu = menu
            .separator()
            .item(item(
                "View ER Diagram",
                IconName::Network,
                Box::new(move |this, window, cx| this.open_er_diagram(k_er.clone(), None, window, cx)),
            ))
            .item(item(
                "Compare & Sync…",
                IconName::GitCompare,
                Box::new(move |this, window, cx| {
                    this.open_compare_sync(k_cmp.clone(), None, window, cx)
                }),
            ))
            .item(item(
                "Duplicate / Transfer Tables…",
                IconName::Copy,
                Box::new(move |this, window, cx| {
                    this.open_database_transfer_dialog(k_dup.clone(), None, window, cx)
                }),
            ))
            .item(item(
                "Server Dashboard",
                IconName::Server,
                Box::new(move |this, window, cx| {
                    this.open_server_dashboard(k_srv.clone(), window, cx)
                }),
            ))
            .separator();
        if !import_disabled {
            menu = menu.item(item(
                "Import file…",
                IconName::Upload,
                Box::new(move |this, window, cx| {
                    this.start_import_picker(k_imp.clone(), None, true, window, cx)
                }),
            ));
        }
        menu = menu.item(item(
            "Backup database…",
            IconName::HardDriveDownload,
            Box::new(move |this, window, cx| {
                this.open_backup_restore_dialog(k_bak.clone(), BackupRestoreTab::Backup, window, cx)
            }),
        ));
        if !read_only {
            menu = menu.item(item(
                "Restore database…",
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
        menu.separator()
            .item(item(
                "Reconnect",
                IconName::PlugZap,
                Box::new(move |this, _, cx| this.reconnect(reconnect_id.clone(), cx)),
            ))
            .item(item(
                "Edit Connection…",
                IconName::Pencil,
                Box::new(move |this, window, cx| this.open_edit_form(edit_id.clone(), window, cx)),
            ))
            .item(item(
                "Connection Hub",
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
    /// The chevron's state (`true`: database rows shown); `None` while there is nothing to show.
    expanded: Option<bool>,
    /// Connecting / failed glyph with its colour and tooltip, shown collapsed or expanded.
    status: Option<(IconName, u32, &'static str)>,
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

pub(super) fn render_section(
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
        .corner_sm()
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
                let expanded = shell
                    .databases
                    .contains_key(&conn.id)
                    .then(|| shell.sidebar_expanded.contains(&conn.id));
                let row = connection_row(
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
                        expanded,
                        status: match shell.databases.get(&conn.id) {
                            Some(Loadable::Loading) => {
                                Some((IconName::RefreshCw, p.muted, "Connecting…"))
                            }
                            Some(Loadable::Failed(LoadError::HostKeyUnknown { .. })) => {
                                Some((IconName::KeyRound, p.danger, "SSH host key"))
                            }
                            Some(Loadable::Failed(_)) => {
                                Some((IconName::CircleAlert, p.danger, "Connection error"))
                            }
                            _ => None,
                        },
                    },
                    cx,
                );
                div()
                    .child(row)
                    .children(super::sidebar::database_rows(shell, p, prefix, conn, cx))
            }))
        })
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

pub(super) fn connection_row(p: &Palette, props: ConnRowProps<'_>, cx: &Context<Shell>) -> impl IntoElement {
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
        expanded,
        status,
    } = props;
    let id = conn.id.clone();
    let star_id = conn.id.clone();
    let toggle_id = conn.id.clone();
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
        .corner_md()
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
                .child(
                    div()
                        .id(SharedString::from(format!("{prefix}-expand-{}", conn.id)))
                        .flex_none()
                        .size(px(12.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when_some(expanded, |d, expanded| {
                            d.cursor_pointer()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_sidebar_connection(&toggle_id, cx);
                                }))
                                .child(
                                    Icon::new(if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .size(px(11.))
                                    .text_color(rgb(p.muted)),
                                )
                        }),
                )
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
                .when_some(status, |d, (icon, color, tip)| {
                    d.child(
                        div()
                            .id(SharedString::from(format!("{prefix}-status-{}", conn.id)))
                            .flex_none()
                            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                            .child(Icon::new(icon).size(px(12.)).text_color(rgb(color))),
                    )
                })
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
                    .pl(px(40.))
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
                            .corner_sm()
                            .type_role(TypeRole::Micro)
                            .bg(rgb(if is_active {
                                composite(p.accent, ACCESS_PILL_ALPHA, canvas_color(p))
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
pub(super) fn connection_menu(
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

pub(super) fn retry_button(
    id: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    ghost_button(SharedString::from(id), "Retry", Some(IconName::RefreshCw)).on_click(on_click)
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
                        Button::new(SharedString::from(format!("{prefix}-trust-host-key-{id}")))
                            .label("Trust and connect")
                            .small()
                            .primary()
                            .on_click(trust),
                    )
                    .child(
                        Button::new(SharedString::from(format!("{prefix}-cancel-host-key-{id}")))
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
pub(super) fn connection_view_menu(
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
