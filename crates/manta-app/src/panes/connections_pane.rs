//! Left pane: saved connections organized into Favorites, collapsible Groups, and Ungrouped,
//! with live search/favorites/tag filtering, 1-click star toggle, and `+` / `Import & Detect`
//! actions. Each row's `⋯` button (shown on hover) and right-click open its menu:
//! Favorite, Edit…, Delete….

use gpui_kit::assets::IconName;
use gpui_kit::component::input::Input;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_org::{ConnectionSection, SectionKind, build_sections};
use manta_app::explorer::Loadable;
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, composite, empty_view, engine_badge, env_dot, error_state, ghost_button,
    icon_button, primary_button, section_label,
};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::Palette;
use manta_core::connection::ConnectionConfig;

use super::{RowMenuKey, Shell};
use crate::views::connection_import_dialog::ImportTab;
use crate::views::plus_menu::menu_item;

const MENU_WIDTH: f32 = 176.;
const MAX_VISIBLE_TAGS: usize = 3;

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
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
        Loadable::Ready(list) if list.is_empty() => {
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
                        ),
                )
                .into_any_element()
        }
        Loadable::Ready(list) => {
            let sections = build_sections(list, &filter);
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
                            .text_xs()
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
                div()
                    .id("connection-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .pb_2()
                    .children(
                        sections
                            .into_iter()
                            .map(|sec| render_section(shell, p, sec, &filter, cx)),
                    )
                    .into_any_element()
            }
        }
    };

    let query_non_empty = !filter.query.trim().is_empty();
    let fav_only = shell.conn_filter_favorites;
    let active_tag = shell.conn_filter_tag.clone();

    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(p.sidebar))
        .border_r_1()
        .border_color(rgb(p.border))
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
                                icon_button(
                                    "filter-favorites",
                                    if fav_only {
                                        IconName::StarFill
                                    } else {
                                        IconName::Star
                                    },
                                    if fav_only {
                                        "Show all connections"
                                    } else {
                                        "Show favorites only"
                                    },
                                )
                                .xsmall()
                                .selected(fav_only)
                                .when(fav_only, |b| b.text_color(rgb(p.warning)))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.toggle_favorites_filter(cx)
                                })),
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
                                    .text_size(px(10.))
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
                    .text_xs()
                    .text_color(rgb(p.danger))
                    .child(err),
            )
        })
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
}

fn render_section(
    shell: &Shell,
    p: &Palette,
    section: ConnectionSection<'_>,
    filter: &manta_app::connection_org::ConnectionFilter,
    cx: &Context<Shell>,
) -> Div {
    let in_favorites = matches!(section.kind, SectionKind::Favorites);
    // Unheaded sections (e.g. flat Ungrouped or favorites-only filter) MUST never be hidden by
    // collapsed state, otherwise connections would disappear with no header to expand them.
    let collapsed = section.show_header && shell.is_connection_group_collapsed(&section.key);

    let header_id: SharedString = match &section.kind {
        SectionKind::Favorites => "sec-fav".into(),
        SectionKind::Ungrouped => "sec-ungrouped".into(),
        SectionKind::Group(name) => SharedString::from(format!("sec-group-{name}")),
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
        SectionKind::Ungrouped => None,
    };

    div()
        .flex()
        .flex_col()
        .when(section.show_header, |d| {
            d.child(
                div()
                    .id(header_id)
                    .flex()
                    .items_center()
                    .gap_1()
                    .mx(px(6.))
                    .mt_1()
                    .px_1p5()
                    .py(px(3.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_connection_group(toggle_key.clone(), cx)
                    }))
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
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.muted))
                            .child(section.title.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(rgb(p.muted))
                            .child(count.to_string()),
                    ),
            )
        })
        .when(!collapsed, |d| {
            d.children(section.items.into_iter().map(|conn| {
                let selected = shell.state.selected_connection() == Some(conn.id.as_str());
                let badge = shell.state.connection_badge_count(&conn.id);
                let menu_key = RowMenuKey {
                    in_favorites,
                    id: conn.id.clone(),
                };
                let menu_open = shell.row_menu.as_ref() == Some(&menu_key);
                row(
                    p,
                    conn,
                    in_favorites,
                    selected,
                    badge,
                    menu_open,
                    filter.tag.as_deref(),
                    cx,
                )
            }))
        })
}

#[allow(clippy::too_many_arguments)]
fn row(
    p: &Palette,
    conn: &ConnectionConfig,
    in_favorites: bool,
    selected: bool,
    pending_approvals: usize,
    menu_open: bool,
    active_tag: Option<&str>,
    cx: &Context<Shell>,
) -> Stateful<Div> {
    let prefix = if in_favorites { "fav" } else { "row" };
    let id = conn.id.clone();
    let star_id = conn.id.clone();
    let menu_key = RowMenuKey {
        in_favorites,
        id: conn.id.clone(),
    };
    let group = SharedString::from(format!("{prefix}-conn-{}", conn.id));
    let is_fav = conn.favorite;
    let tags = &conn.tags;
    let visible_tags = tags.len().min(MAX_VISIBLE_TAGS);
    let overflow_tags = tags.len().saturating_sub(MAX_VISIBLE_TAGS);

    div()
        .id(group.clone())
        .group(group.clone())
        .flex()
        .flex_col()
        .gap_0p5()
        .mx(px(6.))
        .my(px(1.))
        .px_2()
        .py_1p5()
        .rounded(px(7.))
        .text_size(px(12.))
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            // Like a file tree, a row takes keyboard focus so the app shortcuts apply.
            this.focus.focus(window, cx);
            this.select_connection(id.clone(), cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.set_row_menu(menu_key.clone(), true, cx)
            }),
        )
        // Top line: engine badge, name, env dot, quick star, approval badge, row menu.
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(engine_badge(conn.engine, px(18.), cx))
                .child(div().flex_1().min_w_0().truncate().child(conn.name.clone()))
                .child(env_dot(conn.env_tag, cx).flex_none())
                .when(pending_approvals > 0, |d| {
                    d.child(super::worktree_pane::approval_badge(p, pending_approvals))
                })
                .child(
                    div()
                        .flex_none()
                        .my(px(-2.))
                        .when(!is_fav, |d| {
                            d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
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
                    // Negative margins keep the row as tall as without the button.
                    div()
                        .flex_none()
                        .my(px(-2.))
                        .when(!menu_open, |d| {
                            d.opacity(0.).group_hover(group, |s| s.opacity(1.))
                        })
                        .child(row_menu(conn, in_favorites, menu_open, cx)),
                ),
        )
        // Optional second line: compact clickable tag chips.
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
                            .text_size(px(10.))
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
                                .text_size(px(10.))
                                .text_color(rgb(p.muted))
                                .child(format!("+{overflow_tags}")),
                        )
                    }),
            )
        })
}

/// The row's `⋯` button and its menu (also opened by a right-click on the row).
fn row_menu(
    conn: &ConnectionConfig,
    in_favorites: bool,
    open: bool,
    cx: &Context<Shell>,
) -> Popover {
    let prefix = if in_favorites { "fav" } else { "row" };
    let weak = cx.entity().downgrade();
    let key = RowMenuKey {
        in_favorites,
        id: conn.id.clone(),
    };
    let fav_key = key.clone();
    let edit_key = key.clone();
    let delete_key = key.clone();
    let (fav_id, edit_id, delete_id) = (conn.id.clone(), conn.id.clone(), conn.id.clone());
    let is_fav = conn.favorite;

    Popover::new(SharedString::from(format!("{prefix}-conn-menu-{}", conn.id)))
        .anchor(Anchor::TopLeft)
        .open(open)
        .on_open_change(move |open, _, cx| {
            weak.update(cx, |shell, cx| shell.set_row_menu(key.clone(), *open, cx))
                .ok();
        })
        .trigger(
            icon_button(
                SharedString::from(format!("{prefix}-conn-actions-{}", conn.id)),
                IconName::Ellipsis,
                "Connection actions",
            )
            .xsmall()
            .selected(open),
        )
        .p_1p5()
        .child(
            div()
                .w(px(MENU_WIDTH))
                .flex()
                .flex_col()
                .child(
                    menu_item(
                        SharedString::from(format!("{prefix}-conn-fav-{}", conn.id)),
                        if is_fav {
                            IconName::StarOff
                        } else {
                            IconName::Star
                        },
                        if is_fav {
                            "Remove from Favorites"
                        } else {
                            "Add to Favorites"
                        },
                        cx,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.set_row_menu(fav_key.clone(), false, cx);
                            this.toggle_favorite(fav_id.clone(), cx);
                        },
                    )),
                )
                .child(
                    menu_item(
                        SharedString::from(format!("{prefix}-conn-edit-{}", conn.id)),
                        IconName::Pencil,
                        "Edit…",
                        cx,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.set_row_menu(edit_key.clone(), false, cx);
                            this.open_edit_form(edit_id.clone(), window, cx);
                        },
                    )),
                )
                .child(
                    menu_item(
                        SharedString::from(format!("{prefix}-conn-delete-{}", conn.id)),
                        IconName::Trash,
                        "Delete…",
                        cx,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.set_row_menu(delete_key.clone(), false, cx);
                            this.request_delete(delete_id.clone(), window, cx);
                        },
                    )),
                ),
        )
}
