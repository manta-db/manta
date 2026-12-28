//! Center welcome workspace shown when no connection is active: Favorites and Saved
//! connection cards with 1-click connect (auto-resolving the initial database), plus
//! `+ New Connection` and `Import / Detect…` actions.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use gpui_kit::assets::IconName;
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::Loadable;
use manta_app::form::{engine_label, is_file_engine};
use manta_app::ui::assets::APP_LOGO_ASSET;
use manta_app::ui::chrome::{TypeStyleExt, empty_state, ui_rem};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, COUNT_CHIP_ALPHA, access_pill, card, composite, empty_view, engine_badge,
    env_dot, error_state, ghost_button, icon_button, outline_button, primary_button,
};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::ConnectionConfig;

use crate::panes::Shell;
use crate::views::connection_import_dialog::ImportTab;

const MAX_HUB_WIDTH: f32 = 720.;
const MAX_CARD_TAGS: usize = 3;

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let has_connections = matches!(&shell.connections, Loadable::Ready(list) if !list.is_empty());

    let header = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(img(APP_LOGO_ASSET).size(px(28.)).flex_none())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .type_role(TypeRole::PageTitle)
                                .text_color(rgb(p.text))
                                .child(tr("Connection Hub")),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(tr("Select a saved database connection or add a new one")),
                        ),
                ),
        )
        .when(has_connections, |d| {
            let weak_cloud = cx.entity().downgrade();
            let weak_prof = cx.entity().downgrade();
            let weak_bundle = cx.entity().downgrade();
            d.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        outline_button(
                            "hub-open-data-file",
                            tr("Open Data File…"),
                            Some(IconName::File),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_data_file_picker(window, cx);
                        })),
                    )
                    .child(
                        outline_button(
                            "hub-import-connections",
                            tr("Import / Detect…"),
                            Some(IconName::Import),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_import_connections_dialog(ImportTab::Client, window, cx);
                        })),
                    )
                    .child(
                        outline_button("hub-tools-menu", tr("Tools"), Some(IconName::Settings))
                            .dropdown_caret(true)
                            .dropdown_menu(move |menu, _, _| {
                                let weak_cloud = weak_cloud.clone();
                                let weak_prof = weak_prof.clone();
                                let weak_bundle = weak_bundle.clone();
                                menu.item(
                                    MenuItem::new(tr("Cloud / RDS Discovery…"))
                                        .icon(IconName::Globe)
                                        .on_click(move |_, window, cx| {
                                            weak_cloud
                                                .update(cx, |this, cx| {
                                                    this.open_cloud_discovery_dialog(window, cx);
                                                })
                                                .ok();
                                        }),
                                )
                                .item(
                                    MenuItem::new(tr("Credential & SSH Profiles…"))
                                        .icon(IconName::KeyRound)
                                        .on_click(move |_, window, cx| {
                                            weak_prof
                                                .update(cx, |this, cx| {
                                                    this.open_profiles_dialog(window, cx);
                                                })
                                                .ok();
                                        }),
                                )
                                .item(
                                    MenuItem::new(tr("Team Sync & .manta Bundles…"))
                                        .icon(IconName::Folder)
                                        .on_click(move |_, window, cx| {
                                            weak_bundle
                                                .update(cx, |this, cx| {
                                                    this.open_manta_bundle_dialog(window, cx);
                                                })
                                                .ok();
                                        }),
                                )
                            }),
                    )
                    .child(
                        primary_button(
                            "hub-new-connection",
                            tr("New Connection"),
                            Some(IconName::Plus),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_form(window, cx);
                        })),
                    ),
            )
        });

    let body = match &shell.connections {
        Loadable::Loading => empty_state(&p, tr("Loading connections…")).into_any_element(),
        Loadable::Failed(err) => error_state(
            trf!("Could not read connections: {err}", err = err),
            "hub-retry-connections",
            cx.listener(|this, _: &ClickEvent, _, cx| this.reload_connections(cx)),
            cx,
        )
        .into_any_element(),
        Loadable::Ready(list) if list.is_empty() => empty_view(
            IconName::Database,
            tr("No saved connections yet — create one or import from TablePlus, DBeaver, DataGrip, or local project files"),
            cx,
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    primary_button(
                        "hub-empty-new-connection",
                        tr("New Connection"),
                        Some(IconName::Plus),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_form(window, cx);
                    })),
                )
                .child(
                    ghost_button(
                        "hub-empty-import-connections",
                        tr("Import / Detect…"),
                        Some(IconName::Import),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_import_connections_dialog(ImportTab::Client, window, cx);
                    })),
                )
                .child(
                    ghost_button(
                        "hub-empty-manta-bundle",
                        tr("Team / .manta…"),
                        Some(IconName::Folder),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_manta_bundle_dialog(window, cx);
                    })),
                )
                .child(
                    ghost_button(
                        "hub-empty-open-data-file",
                        tr("Open Data File…"),
                        Some(IconName::File),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_data_file_picker(window, cx);
                    })),
                )
                .child(
                    ghost_button(
                        "hub-empty-cloud-discovery",
                        tr("Cloud / RDS…"),
                        Some(IconName::Globe),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_cloud_discovery_dialog(window, cx);
                    })),
                )
                .child(
                    ghost_button(
                        "hub-empty-profiles",
                        tr("Profiles…"),
                        Some(IconName::KeyRound),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_profiles_dialog(window, cx);
                    })),
                ),
        )
        .into_any_element(),
        Loadable::Ready(list) => {
            let favorites: Vec<&ConnectionConfig> = list.iter().filter(|c| c.favorite).collect();
            let others: Vec<&ConnectionConfig> = list.iter().filter(|c| !c.favorite).collect();
            let saved_heading = if favorites.is_empty() {
                tr("Saved Connections")
            } else {
                tr("Other Connections")
            };
            div()
                .flex()
                .flex_col()
                .gap_5()
                .when(!favorites.is_empty(), |d| {
                    d.child(connection_section(shell, tr("Favorites"), &favorites, cx))
                })
                .when(!others.is_empty(), |d| {
                    d.child(connection_section(shell, saved_heading, &others, cx))
                })
                .into_any_element()
        }
    };

    div()
        .size_full()
        .flex()
        .flex_col()
        .child(
            div()
                .id("connection-hub")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    div()
                        .w_full()
                        .max_w(ui_rem(MAX_HUB_WIDTH))
                        .mx_auto()
                        .px_6()
                        .py_8()
                        .flex()
                        .flex_col()
                        .gap_6()
                        .child(header)
                        .child(body),
                ),
        )
}

fn connection_section(
    shell: &Shell,
    title: &str,
    items: &[&ConnectionConfig],
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    div()
        .flex()
        .flex_col()
        .gap_2p5()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .type_role(TypeRole::SectionTitle)
                        .text_color(rgb(p.text))
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.text))
                        .bg(with_alpha(p.muted, COUNT_CHIP_ALPHA))
                        .corner_md()
                        .px_1p5()
                        .py(px(1.0))
                        .child(items.len().to_string()),
                ),
        )
        .child(
            div()
                .grid()
                .grid_cols(2)
                .gap_2p5()
                .children(items.iter().map(|conn| connection_card(shell, conn, cx))),
        )
}

fn connection_card(
    shell: &Shell,
    conn: &ConnectionConfig,
    cx: &Context<Shell>,
) -> Stateful<Div> {
    let p = palette(cx);
    let id = conn.id.clone();
    let star_id = conn.id.clone();
    let edit_id = conn.id.clone();
    let is_fav = conn.favorite;
    let pending = shell.state.connection_badge_count(&conn.id);
    let subtitle = connection_subtitle(conn);
    let visible_tags = conn.tags.len().min(MAX_CARD_TAGS);
    let overflow_tags = conn.tags.len().saturating_sub(MAX_CARD_TAGS);
    let group_name = SharedString::from(format!("hub-card-{}", conn.id));

    card(cx)
        .id(group_name.clone())
        .group(group_name.clone())
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.focus.focus(window, cx);
            this.select_connection(id.clone(), cx);
        }))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(engine_badge(conn.engine, px(24.), cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(conn.name.clone()),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .font_family(mono_font(cx))
                                .text_color(rgb(p.muted))
                                .truncate()
                                .child(subtitle),
                        ),
                )
                .when(pending > 0, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.warning))
                            .child(format!("⚠ {pending}")),
                    )
                })
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_0p5()
                        .child(
                            div()
                                .when(!is_fav, |d| {
                                    d.opacity(0.)
                                        .group_hover(group_name.clone(), |s| s.opacity(1.))
                                })
                                .child(
                                    icon_button(
                                        SharedString::from(format!("hub-star-{}", conn.id)),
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
                                .opacity(0.)
                                .group_hover(group_name, |s| s.opacity(1.))
                                .child(
                                    icon_button(
                                        SharedString::from(format!("hub-edit-{}", conn.id)),
                                        IconName::Pencil,
                                        tr("Edit connection…"),
                                    )
                                    .size(ButtonSize::IconSm)
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.open_edit_form(edit_id.clone(), window, cx);
                                        },
                                    )),
                                ),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(env_dot(conn.env_tag, cx))
                .child(access_pill(conn.access_mode, cx))
                .when_some(
                    conn.group.as_deref().map(str::trim).filter(|g| !g.is_empty()),
                    |d, group| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py(px(1.))
                                .corner_sm()
                                .bg(rgb(p.sidebar))
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(Icon::new(IconName::FolderClosed).size(ui_rem(11.)))
                                .child(div().max_w(ui_rem(90.)).truncate().child(group.to_string())),
                        )
                    },
                )
                .children(conn.tags.iter().take(visible_tags).map(|tag| {
                    div()
                        .max_w(ui_rem(72.))
                        .truncate()
                        .px_1()
                        .py(px(0.5))
                        .corner_sm()
                        .type_role(TypeRole::Micro)
                        .bg(rgb(composite(p.accent, ACCESS_PILL_ALPHA, p.bg)))
                        .text_color(rgb(p.accent))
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
}

fn connection_subtitle(conn: &ConnectionConfig) -> String {
    if is_file_engine(conn.engine) {
        return conn
            .file_path
            .as_ref()
            .map(|p| p.display().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| engine_label(conn.engine).to_string());
    }
    let host = conn.host.as_deref().unwrap_or("localhost");
    let mut base = match conn.port {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    if let Some(db) = conn.default_database.as_deref().filter(|d| !d.is_empty()) {
        base.push_str(&format!(" / {db}"));
    }
    base
}
