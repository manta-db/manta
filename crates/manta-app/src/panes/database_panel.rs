//! Right-panel Database panel: the selected connection's databases, the active one expanded into
//! its object tree (Saved queries, linked SQL folder, table folders, Schemas -> Tables / Views,
//! Routines) with an inline filter; or the connection-level state (connecting, error, empty).
use gpui_kit::assets::IconName;
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use gpui_kit::component::input::Input;
use manta_app::ui::menu::{ContextMenuExt as _, DropdownMenuExt as _, Menu, MenuItem};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt, ui_rem};
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_app::ui::tokens::{Palette, ROW_HEIGHT, SUB_STRIP_HEIGHT, TypeRole};
use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::driver::RoutineInfo;

use std::collections::{HashMap, HashSet};

use manta_app::explorer::{
    FilteredExplorer, LoadError, Loadable, RoutineGroup, SchemaGroup, filter_explorer_tree,
    group_routines, kind_heading, shows_schema_level, tree_schemas,
};
use manta_app::grid::{object_ref, split_object_ref};
use manta_app::state::{SplitSide, TabKind};
use super::workspace_pane::DraggedObject;
use manta_app::table_ops::TableOpKind;
use manta_core::connection::{AccessMode, EngineKind};
use manta_drivers::sql_util::quote_qualified;

use super::Shell;
use super::explorer_pane::{approval_badge, database_error, render_header_menu, retry_button};
use crate::views::routine_view::routine_icon;
use manta_app::ui::components::{COUNT_CHIP_ALPHA, empty_view, ghost_button, icon_button, section_label};

const INDENT: f32 = 12.;

const PREFIX: &str = "dbpanel";

fn selected(shell: &Shell) -> Option<&ConnectionConfig> {
    shell
        .state
        .selected_connection()
        .and_then(|id| shell.connection(id))
}

/// The selected connection's name for the right dock's subtitle, and the active database's key
/// to refresh while its tree shows.
pub(crate) fn header_info(shell: &Shell) -> Option<(String, Option<WorktreeKey>)> {
    let conn = selected(shell)?;
    let listed =
        matches!(shell.databases.get(&conn.id), Some(Loadable::Ready(dbs)) if !dbs.is_empty());
    let key = shell
        .state
        .active_worktree_key()
        .filter(|k| listed && k.connection_id == conn.id)
        .cloned();
    Some((conn.name.clone(), key))
}

/// A failed connection's prompt (host-key trust, retry) draws here only while the center shows
/// something else (an open database of that connection, or a data file); otherwise the center
/// card carries it and this panel shows a one-line status.
pub(super) fn prompt_in_panel(data_file_open: bool, owns_active: bool) -> bool {
    data_file_open || owns_active
}

/// The selected connection's databases, one row each, with the active one expanded into its
/// filter and object tree, all in one scroll; or the connection-level state when there is no list.
pub(super) fn render(shell: &Shell, _: &mut Window, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let Some(conn) = selected(shell) else {
        return div().size_full().child(empty_view(IconName::Database, "No connection", cx));
    };
    let active_key = shell
        .state
        .active_worktree_key()
        .filter(|k| k.connection_id == conn.id);
    let dbs = match shell.databases.get(&conn.id) {
        None | Some(Loadable::Loading) => {
            return div().size_full().child(empty_view(IconName::Database, "Connecting…", cx));
        }
        Some(Loadable::Failed(err)) => {
            let body = if prompt_in_panel(shell.data_file_view.is_some(), active_key.is_some()) {
                database_error(PREFIX, &conn.id, err, cx)
            } else {
                let label = match err {
                    LoadError::HostKeyUnknown { .. } => "SSH host key",
                    _ => "Connection error",
                };
                div()
                    .px_3()
                    .py_3()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(Icon::new(IconName::CircleAlert).size(px(12.)).flex_none())
                    .child(label)
            };
            return div()
                .size_full()
                .child(
                    div()
                        .id("database-panel-error")
                        .size_full()
                        .overflow_y_scroll()
                        .child(body),
                );
        }
        Some(Loadable::Ready(dbs)) if dbs.is_empty() => {
            return div().size_full().child(empty_view(IconName::Database, "No databases", cx));
        }
        Some(Loadable::Ready(dbs)) => dbs,
    };
    div().size_full().flex().flex_col().child(
        div()
            .id("database-panel-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .py_1()
            .children(dbs.iter().map(|db| {
                let row = database_row(shell, &p, conn, db, cx);
                match active_key.filter(|k| k.database == *db) {
                    Some(key) => div()
                        .child(row)
                        .child(div().pl(px(INDENT)).child(active_database(shell, conn, key, cx)))
                        .into_any_element(),
                    None => row,
                }
            })),
    )
}

/// The active database's filter and object tree, under its row.
fn active_database(
    shell: &Shell,
    conn: &ConnectionConfig,
    key: &WorktreeKey,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let tree_query = shell.tree_filter.read(cx).value().to_string();
    let filter = div()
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
                    .manta_input(InputSize::Regular)
                    .prefix(Icon::new(IconName::Search).size(ui_rem(14.))),
            ),
        )
        .when(!tree_query.trim().is_empty(), |d| {
            d.child(
                icon_button("clear-tree-filter", IconName::Close, "Clear object filter")
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.tree_filter
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        cx.notify();
                    })),
            )
        });
    div()
        .flex()
        .flex_col()
        .child(filter)
        .child(render_active_database_tree(shell, conn, key, &tree_query, cx))
}

/// One database of the selected connection: icon, name, tab count, approvals, and on the active
/// one the `⋯` / right-click actions menu.
fn database_row(
    shell: &Shell,
    p: &Palette,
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
    let row_id = SharedString::from(format!("{PREFIX}-db-{}-{db}", conn.id));
    let target = key.clone();
    let row = div()
        .id(row_id.clone())
        .flex()
        .items_center()
        .gap(ui_rem(9.))
        .mx(ui_rem(6.))
        .px(ui_rem(8.))
        .h(ui_rem(ROW_HEIGHT))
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
                .size(ui_rem(14.))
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
            .size(ButtonSize::IconSm)
            .dropdown_menu(menu()),
        ),
    )
    .context_menu(menu())
    .into_any_element()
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
    let filtered = filter_explorer_tree(
        tree_query,
        &saved_pairs,
        all_groups,
        all_routines,
        &[],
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
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .px_3()
            .py_4()
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child("No matching items"),
            )
            .child(
                ghost_button("clear-explorer-tree-filter", "Clear filter", None)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.tree_filter
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        cx.notify();
                    })),
            )
            .into_any_element();
    }

    div()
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
        .into_any_element()
}

pub(super) fn row(depth: usize) -> Div {
    div()
        .flex()
        .items_center()
        .gap(ui_rem(9.))
        .mx(ui_rem(6.))
        .pl(ui_rem(8. + INDENT * depth as f32))
        .pr(ui_rem(8.))
        .h(ui_rem(ROW_HEIGHT))
        .corner_md()
        .type_role(TypeRole::Body)
}

pub(super) fn section_count_heading(
    collapse_key: String,
    collapsed: bool,
    depth: usize,
    text: &str,
    shown: usize,
    total: usize,
    query_active: bool,
    action: Option<MantaButton>,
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
            .child(text.to_string())
            .child(
                div()
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.text))
                    .bg(with_alpha(p.muted, COUNT_CHIP_ALPHA))
                    .corner_md()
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
        .corner_md()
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
                        .size(ui_rem(14.))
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
                        MantaButton::new(SharedString::from(format!("saved-delete-yes-{slug}")))
                            .label("Yes")
                            .danger()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.delete_saved_query(&yes, &no, cx);
                            })),
                    )
                    .child(
                        MantaButton::new(SharedString::from(format!("saved-delete-no-{slug}")))
                            .label("No")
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
                            .size(ButtonSize::IconSm)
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
                    .size(ButtonSize::IconSm)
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
                .and_then(|wt| wt.active_tab().and_then(|id| wt.tabs.iter().find(|t| t.id == id)))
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
    let has_focus = shell.state.worktree(key).is_some_and(|wt| wt.active_tab().is_some());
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
                        .size(ui_rem(14.))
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
                            MenuItem::new("View ER Diagram")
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
                            MenuItem::new("Compare & Sync…")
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
                            MenuItem::new("Duplicate / Transfer Tables…")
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
                    .size(ButtonSize::IconSm)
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
                            let payload = DraggedObject {
                                key: key.clone(),
                                object: object.clone(),
                                icon,
                            };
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
                                    Icon::new(icon).size(ui_rem(14.)).text_color(rgb(if is_active {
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
                                .on_drag(payload, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                                .context_menu(object_context_menu(
                                    weak_shell.clone(),
                                    ObjectMenuCtx {
                                        key: key.clone(),
                                        engine,
                                        object: menu_object,
                                        open_icon: icon,
                                        is_table,
                                        read_only,
                                        has_focus,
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
        .child(Icon::new(icon).size(ui_rem(14.)).text_color(rgb(p.muted)))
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
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
    move |menu, _, _| {
        let (shell_open, key_open, r_open) = (shell.clone(), key.clone(), routine.clone());
        let (shell_query, key_query, r_query) = (shell.clone(), key.clone(), routine.clone());
        let (shell_ddl, key_ddl, r_ddl) = (shell.clone(), key.clone(), routine.clone());
        let name = routine.display_name();
        menu.item(
            MenuItem::new("Open")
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
            MenuItem::new("Open in Query")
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
            MenuItem::new("Copy name")
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                }),
        )
        .item(
            MenuItem::new("Copy DDL")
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
    /// Whether a pane is focused, so a table can open beside it.
    has_focus: bool,
}

fn object_context_menu(
    shell: WeakEntity<Shell>,
    ctx: ObjectMenuCtx,
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
    move |menu, _, cx| {
        let ObjectMenuCtx {
            key,
            engine,
            object,
            open_icon,
            is_table,
            read_only,
            has_focus,
        } = &ctx;
        let (shell_open, key_open, obj_open) = (shell.clone(), key.clone(), object.clone());
        let (shell_beside, key_beside, obj_beside) = (shell.clone(), key.clone(), object.clone());
        let (shell_struct, key_struct, obj_struct) = (shell.clone(), key.clone(), object.clone());
        let (shell_query, key_query, obj_query) = (shell.clone(), key.clone(), object.clone());
        let engine = *engine;

        let mut menu = menu
            .item(
                MenuItem::new("Open Data")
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
                MenuItem::new("Open Beside Focused Pane")
                    .icon(IconName::Columns2)
                    .disabled(!*has_focus)
                    .on_click(move |_, window, cx| {
                        shell_beside
                            .update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                let Some(target) = this
                                    .state
                                    .worktree(&key_beside)
                                    .and_then(|wt| wt.active_tab())
                                else {
                                    return;
                                };
                                this.open_object_beside(
                                    &key_beside,
                                    obj_beside.clone(),
                                    target,
                                    SplitSide::Right,
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    }),
            )
            .item(
                MenuItem::new("Open Structure")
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
                MenuItem::new("New Query")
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
                    MenuItem::new("Export Table…")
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
                    MenuItem::new("Import data…")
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
                    MenuItem::new("Copy table to…")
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
                    MenuItem::new(label)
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
                    MenuItem::new("New folder…")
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
                    MenuItem::new("Remove from folder")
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
                    MenuItem::new(label)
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
        .corner_md()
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
                .size(ButtonSize::IconSm)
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
            .size(ButtonSize::IconSm)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.refresh_linked_sql_folder(&refresh_key, cx);
            })),
        )
        .child(
            icon_button("linked-sql-unlink", IconName::Close, "Unlink SQL folder")
                .size(ButtonSize::IconSm)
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
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(input).manta_input(InputSize::Regular)),
                )
                .child(
                    icon_button("linked-sql-new-ok", IconName::Check, "Create")
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.confirm_new_linked_sql_file(window, cx);
                        })),
                )
                .child(
                    icon_button("linked-sql-new-cancel", IconName::Close, "Cancel")
                        .size(ButtonSize::IconSm)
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
                        .size(ui_rem(14.))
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
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(input).manta_input(InputSize::Regular)),
                        )
                        .child(
                            icon_button("new-folder-ok", IconName::Check, "Create")
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.confirm_new_table_folder(window, cx);
                                })),
                        )
                        .child(
                            icon_button("new-folder-cancel", IconName::Close, "Cancel")
                                .size(ButtonSize::IconSm)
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
                    .size(ui_rem(14.))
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
                    .size(ButtonSize::IconSm)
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
                            MenuItem::new("Remove from folder")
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
                                .size(ButtonSize::IconSm)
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

#[cfg(test)]
mod tests {
    use super::prompt_in_panel;

    #[test]
    fn connect_prompt_draws_where_the_center_does_not() {
        // The center shows the prompt card: the panel shows only a status line.
        assert!(!prompt_in_panel(false, false));
        // The center shows tabs of the connection's open database, or a data file.
        assert!(prompt_in_panel(false, true));
        assert!(prompt_in_panel(true, false));
        assert!(prompt_in_panel(true, true));
    }
}
