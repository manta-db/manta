//! Middle pane: the databases (worktrees) of the selected connection and, under the active
//! one, its saved queries and its `Schemas -> Tables/Views` tree; clicking an object opens its
//! Table tab, clicking a saved query its Query tab.
//! Everything is loaded off the UI thread.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{
    LoadError, Loadable, RoutineGroup, SchemaGroup, group_routines, kind_heading,
    shows_schema_level, tree_schemas,
};
use manta_app::grid::object_ref;
use manta_app::table_ops::TableOpKind;
use manta_app::ui::brand::agent_icon;
use manta_app::ui::chrome::empty_state;
use manta_app::ui::components::{engine_badge, ghost_button, icon_button, section_label};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_app::ui::tokens::Palette;
use manta_core::agent::AgentKind;
use manta_core::connection::{ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::RoutineInfo;

use super::Shell;
use crate::views::backup_restore_dialog::BackupRestoreTab;
use crate::views::routine_view::routine_icon;

/// Left padding added per tree level.
const INDENT: f32 = 12.;

const ER_DIAGRAM_HEADER_TOOLTIP: &str = if cfg!(target_os = "macos") {
    "View ER Diagram (Cmd+Shift+D)"
} else {
    "View ER Diagram (Ctrl+Shift+D)"
};

pub fn render(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let conn = shell
        .state
        .selected_connection()
        .and_then(|id| shell.connection(id));
    let pane = div()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(p.sidebar2))
        .border_r_1()
        .border_color(rgb(p.border));
    let Some(conn) = conn else {
        return pane
            .child(div().pl(px(14.)).pr_2().pt_2().pb_1().child(section_label(
                "Databases",
                None,
                cx,
            )))
            .child(empty_state(p, "Select a connection"));
    };
    let id = conn.id.clone();
    let body = match shell.databases.get(&id) {
        None | Some(Loadable::Loading) => empty_state(p, "Loading databases…").into_any_element(),
        Some(Loadable::Failed(err)) => database_error(&id, err, cx).into_any_element(),
        Some(Loadable::Ready(dbs)) if dbs.is_empty() => {
            empty_state(p, "No databases").into_any_element()
        }
        Some(Loadable::Ready(dbs)) => {
            let active = shell.state.active_worktree_key();
            div()
                .id("worktree-list")
                .flex_1()
                .overflow_y_scroll()
                .pb_2()
                .children(dbs.iter().map(|db| {
                    let key = WorktreeKey::new(id.clone(), db.clone());
                    let selected = active == Some(&key);
                    let expanded = selected && !shell.collapsed.contains(&key);
                    let badge = shell.state.badge_count(&key);
                    div()
                        .child(database_row(
                            shell,
                            &key,
                            selected,
                            expanded,
                            badge,
                            conn.access_mode == manta_core::connection::AccessMode::ReadOnly,
                            cx,
                        ))
                        .when(expanded, |d| {
                            d.child(saved_queries(shell, &key, cx))
                                .child(object_tree(shell, &key, cx))
                        })
                        .child(live_agents(shell, &key, cx))
                }))
                .into_any_element()
        }
    };
    pane.child(header(shell, conn, cx))
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
}

/// The connection's engine badge and name with `Refresh` (re-reads the active database's
/// object tree) and `Reconnect` (drops the cached connection, including its SSH tunnel, and
/// connects afresh).
fn header(shell: &Shell, conn: &ConnectionConfig, cx: &Context<Shell>) -> Div {
    let id = conn.id.as_str();
    let active = shell
        .state
        .active_worktree_key()
        .filter(|k| k.connection_id == id)
        .cloned();
    let reconnect = {
        let id = id.to_string();
        cx.listener(move |this, _: &ClickEvent, _, cx| this.reconnect(id.clone(), cx))
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .pl(px(14.))
        .pr_2()
        .pt_1p5()
        .pb_1()
        .child(engine_badge(conn.engine, px(18.), cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(conn.name.clone()),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_0p5()
                .when_some(active, |d, key| {
                    let er_key = key.clone();
                    let import_key = key.clone();
                    let backup_key = key.clone();
                    let import_disabled =
                        conn.access_mode == manta_core::connection::AccessMode::ReadOnly
                            || shell.is_import_running(&key);
                    let import_tip =
                        if conn.access_mode == manta_core::connection::AccessMode::ReadOnly {
                            "Connection is read-only"
                        } else if shell.is_import_running(&key) {
                            "An import is already running"
                        } else {
                            "Import file… (CSV, TSV, JSON, JSONL, XLSX, SQL)"
                        };
                    d.child(
                        icon_button(
                            "er-diagram-header",
                            IconName::Network,
                            ER_DIAGRAM_HEADER_TOOLTIP,
                        )
                        .xsmall()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_er_diagram(er_key.clone(), None, window, cx);
                        })),
                    )
                    .child(
                        icon_button(
                            "backup-restore-header",
                            IconName::DatabaseBackup,
                            "Backup & Restore database…",
                        )
                        .xsmall()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_backup_restore_dialog(
                                backup_key.clone(),
                                BackupRestoreTab::Backup,
                                window,
                                cx,
                            );
                        })),
                    )
                    .child(
                        icon_button("import-file-header", IconName::Upload, import_tip)
                            .xsmall()
                            .disabled(import_disabled)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.start_import_picker(
                                    import_key.clone(),
                                    None,
                                    true,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        icon_button(
                            "refresh-objects",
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
                .child(
                    icon_button(
                        SharedString::from(format!("reconnect-{id}")),
                        IconName::PlugZap,
                        "Reconnect",
                    )
                    .xsmall()
                    .on_click(reconnect),
                ),
        )
}

/// A rounded, hoverable tree row at `depth` (0 = database level).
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
        .text_size(px(12.))
}

/// `TABLES n`-style heading at `depth`, with an optional trailing action button.
fn section(depth: usize, text: &str, count: usize, cx: &App) -> Div {
    section_with_action(depth, text, count, None, cx)
}

fn section_with_action(
    depth: usize,
    text: &str,
    count: usize,
    action: Option<Button>,
    cx: &App,
) -> Div {
    div()
        .flex()
        .items_center()
        .pl(px(14. + INDENT * depth as f32))
        .pr_2()
        .pt_2()
        .pb(px(3.))
        .child(section_label(text, Some(count), cx))
        .child(div().flex_1())
        .children(action)
}

fn database_row(
    shell: &Shell,
    key: &WorktreeKey,
    selected: bool,
    expanded: bool,
    pending_approvals: usize,
    read_only: bool,
    cx: &Context<Shell>,
) -> impl IntoElement {
    let p = palette(cx);
    let target = key.clone();
    let weak_shell = cx.entity().downgrade();
    let import_key = key.clone();
    let import_disabled = read_only || shell.is_import_running(key);
    row(0)
        .id(SharedString::from(format!("worktree-{}", key.as_slug())))
        .mt_1()
        .gap_1p5()
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            // Like a file tree, a row takes keyboard focus so the app shortcuts apply.
            this.focus.focus(window, cx);
            this.select_worktree(target.clone(), cx);
        }))
        .context_menu(move |menu, _, _| {
            let weak_er = weak_shell.clone();
            let weak_compare = weak_shell.clone();
            let weak_dashboard = weak_shell.clone();
            let weak_import = weak_shell.clone();
            let weak_backup = weak_shell.clone();
            let weak_restore = weak_shell.clone();
            let wk_er = import_key.clone();
            let wk_compare = import_key.clone();
            let wk_dashboard = import_key.clone();
            let wk_import = import_key.clone();
            let wk_backup = import_key.clone();
            let wk_restore = import_key.clone();
            menu.item(
                PopupMenuItem::new("View ER Diagram")
                    .icon(IconName::Network)
                    .on_click(move |_, window, cx| {
                        weak_er
                            .update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.open_er_diagram(wk_er.clone(), None, window, cx);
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
                                this.open_compare_sync(wk_compare.clone(), None, window, cx);
                            })
                            .ok();
                    }),
            )
            .item(
                PopupMenuItem::new("Server Dashboard")
                    .icon(IconName::Server)
                    .on_click(move |_, window, cx| {
                        weak_dashboard
                            .update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.open_server_dashboard(wk_dashboard.clone(), window, cx);
                            })
                            .ok();
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("Import file…")
                    .icon(IconName::Upload)
                    .disabled(import_disabled)
                    .on_click(move |_, window, cx| {
                        weak_import
                            .update(cx, |this, cx| {
                                this.start_import_picker(wk_import.clone(), None, true, window, cx);
                            })
                            .ok();
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("Backup database…")
                    .icon(IconName::HardDriveDownload)
                    .on_click(move |_, window, cx| {
                        weak_backup
                            .update(cx, |this, cx| {
                                this.open_backup_restore_dialog(
                                    wk_backup.clone(),
                                    BackupRestoreTab::Backup,
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    }),
            )
            .item(
                PopupMenuItem::new("Restore database…")
                    .icon(IconName::HardDriveUpload)
                    .disabled(read_only)
                    .on_click(move |_, window, cx| {
                        weak_restore
                            .update(cx, |this, cx| {
                                this.open_backup_restore_dialog(
                                    wk_restore.clone(),
                                    BackupRestoreTab::Restore,
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    }),
            )
        })
        .child(
            Icon::new(if expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(px(12.))
            .text_color(rgb(p.muted)),
        )
        .child(
            Icon::new(IconName::Database)
                .size(px(14.))
                .text_color(rgb(if selected { p.accent } else { p.muted })),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                .child(key.database.clone()),
        )
        .when(pending_approvals > 0, |d| {
            d.child(approval_badge(p, pending_approvals))
        })
}

/// `⚠ N`: approvals waiting in a database (or connection) that is not on screen.
pub fn approval_badge(p: &Palette, count: usize) -> Div {
    div()
        .flex_none()
        .text_xs()
        .text_color(rgb(p.warning))
        .child(format!("⚠ {count}"))
}

/// The database's agents under an `AGENTS n` heading, each with its status; clicking one
/// selects the database, shows its tab and focuses its terminal.
fn live_agents(shell: &Shell, key: &WorktreeKey, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    let sessions = shell
        .state
        .worktree(key)
        .map(|wt| wt.live_agents.as_slice())
        .unwrap_or_default();
    let rows: Vec<_> = sessions
        .iter()
        .filter_map(|session_id| {
            let agent = shell.agents.get(session_id)?;
            let name = shell.agent_name(session_id)?;
            let target = session_id.clone();
            let running = agent.exit.is_none();
            Some(
                row(1)
                    .id(SharedString::from(format!("live-agent-{session_id}")))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.focus_agent(&target, window, cx);
                    }))
                    .child(
                        Icon::new(agent_icon(agent.kind))
                            .size(px(13.))
                            .text_color(rgb(if agent.kind == AgentKind::ClaudeCode {
                                p.accent
                            } else {
                                p.muted
                            })),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(rgb(if running { p.success } else { p.muted }))
                            .child(if running { "● running" } else { "exited" }),
                    ),
            )
        })
        .collect();
    if rows.is_empty() {
        return div();
    }
    div()
        .child(section(1, "Agents", rows.len(), cx))
        .children(rows)
}

/// The database's saved queries under a `SAVED QUERIES n` heading (nothing when there are
/// none). Clicking one opens its Query tab; the hover trash icon asks "Delete?" on the row.
fn saved_queries(shell: &Shell, key: &WorktreeKey, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    let saved = shell.library.read(cx).data().saved(key);
    if saved.is_empty() {
        return div();
    }
    let rows: Vec<_> = saved
        .iter()
        .map(|query| {
            let slug = format!("{}-{}", key.as_slug(), query.id);
            let asking = shell
                .saved_delete
                .as_ref()
                .is_some_and(|(k, id)| k == key && *id == query.id);
            let row = row(1)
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
                            .text_xs()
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
                    // Focus first: the Query tab focuses its editor after this.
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
    div()
        .child(section(1, "Saved queries", rows.len(), cx))
        .children(rows)
}

fn object_tree(shell: &Shell, key: &WorktreeKey, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    let read_only = shell.is_read_only(key);
    let conn = shell.connection(&key.connection_id);
    let routines = match shell.routines.get(key) {
        Some(Loadable::Ready(list)) => list.as_slice(),
        _ => &[],
    };
    let tree = match shell.objects.get(key) {
        None | Some(Loadable::Loading) => row(1).text_color(rgb(p.muted)).child("Loading objects…"),
        Some(Loadable::Failed(err)) => {
            let target = key.clone();
            div()
                .pl(px(14. + INDENT))
                .pr_3()
                .py_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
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
        Some(Loadable::Ready(groups)) if groups.is_empty() && routines.is_empty() => {
            let empty = row(1)
                .text_color(rgb(p.muted))
                .child(div().flex_1().min_w_0().truncate().child("No tables or views"));
            if conn.is_some() && !read_only {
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
        Some(Loadable::Ready(groups)) => {
            let engine = conn.map(|c| c.engine);
            // A schema holding only routines has no object group: show it with no kinds.
            let schemas: Vec<SchemaGroup> = tree_schemas(groups, routines)
                .into_iter()
                .map(|schema| SchemaGroup {
                    schema,
                    kinds: Vec::new(),
                })
                .collect();
            let with_schema = shows_schema_level(&key.database, &schemas);
            let mut routine_groups = group_routines(routines);
            div().children(schemas.iter().map(|s| {
                let group = groups.iter().find(|g| g.schema == s.schema).unwrap_or(s);
                let routines = routine_groups.remove(&s.schema).unwrap_or_default();
                schema_group(key, engine, read_only, group, routines, with_schema, cx)
            }))
        }
    };
    match (shell.objects.get(key), shell.routines.get(key)) {
        (Some(Loadable::Ready(_)), Some(Loadable::Failed(err))) => tree.child(
            row(1)
                .text_color(rgb(p.muted))
                .child(format!("Couldn't load routines: {err}")),
        ),
        _ => tree,
    }
}

/// Lucide icon for an object kind: an eye for views, a table for everything else.
fn kind_icon(kind: &str) -> IconName {
    if kind.contains("view") {
        IconName::Eye
    } else {
        IconName::Table
    }
}

/// One schema's objects (under a schema row when `with_schema`), each kind under a
/// `TABLES n` / `VIEWS n` heading; clicking an object opens (or shows) its Table tab, and
/// right-clicking offers `Open Table`, `Open Structure`, and (for tables) lifecycle ops.
/// The schema's routines follow, one `FUNCTIONS n`-style heading per kind.
fn schema_group(
    key: &WorktreeKey,
    engine: Option<EngineKind>,
    read_only: bool,
    group: &SchemaGroup,
    routines: Vec<RoutineGroup>,
    with_schema: bool,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let shell = cx.entity().downgrade();
    let (header, depth) = match &group.schema {
        Some(schema) if with_schema => {
            let schema_row = row(1)
                .id(SharedString::from(format!(
                    "schema-{}-{schema}",
                    key.as_slug()
                )))
                .child(
                    Icon::new(IconName::Layers)
                        .size(px(13.))
                        .text_color(rgb(p.muted)),
                )
                .child(div().flex_1().min_w_0().truncate().child(schema.clone()));
            let header = if engine == Some(EngineKind::Postgres) {
                let weak_er = shell.clone();
                let wk_er = key.clone();
                let sc_er = schema.clone();
                schema_row
                    .hover(|s| s.bg(rgb(p.hover)))
                    .context_menu(move |menu, _, _| {
                        let weak_er = weak_er.clone();
                        let wk_er = wk_er.clone();
                        let sc_er = sc_er.clone();
                        let weak_compare = weak_er.clone();
                        let wk_compare = wk_er.clone();
                        let sc_compare = sc_er.clone();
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
                    })
                    .into_any_element()
            } else {
                schema_row.into_any_element()
            };
            (Some(header), 2)
        }
        _ => (None, 1),
    };
    div()
        .children(header)
        .children(group.kinds.iter().map(|kind| {
            let icon = kind_icon(&kind.kind);
            let is_table = kind.kind == "table";
            let new_table_btn = (is_table && engine.is_some() && !read_only).then(|| {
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
                    this.focus.focus(window, cx);
                    this.open_new_table(target.clone(), schema.clone(), window, cx);
                }))
            });
            div()
                .child(section_with_action(
                    depth,
                    &kind_heading(&kind.kind),
                    kind.objects.len(),
                    new_table_btn,
                    cx,
                ))
                .children(kind.objects.iter().map(|name| {
                    let row = row(depth)
                        .child(Icon::new(icon).size(px(13.)).text_color(rgb(p.muted)))
                        .child(div().flex_1().min_w_0().truncate().child(name.clone()));
                    let Some(engine) = engine else {
                        return row.into_any_element();
                    };
                    let object = object_ref(engine, group.schema.as_deref(), name);
                    let target = key.clone();
                    let menu_target = key.clone();
                    let menu_object = object.clone();
                    let menu_shell = shell.clone();
                    row.id(SharedString::from(format!(
                        "object-{}-{object}",
                        key.as_slug()
                    )))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        // Focus first: a view the tab opens may focus itself after this.
                        this.focus.focus(window, cx);
                        this.open_object(&target, object.clone(), cx);
                    }))
                    .context_menu(object_context_menu(
                        menu_shell,
                        menu_target,
                        menu_object,
                        icon,
                        is_table,
                        read_only,
                    ))
                    .into_any_element()
                }))
        }))
        .children(routines.into_iter().map(|g| {
            let icon = routine_icon(g.kind);
            div()
                .child(section(
                    depth,
                    &kind_heading(g.kind.as_str()),
                    g.items.len(),
                    cx,
                ))
                .children(
                    g.items
                        .into_iter()
                        .map(|r| routine_row(&shell, key, depth, icon, r, cx)),
                )
        }))
}

/// A routine: its name with a muted `(signature)` or ` on <table>`; a click opens its tab.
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

fn object_context_menu(
    shell: WeakEntity<Shell>,
    key: WorktreeKey,
    object: String,
    open_icon: IconName,
    is_table: bool,
    read_only: bool,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let (shell_open, key_open, obj_open) = (shell.clone(), key.clone(), object.clone());
        let (shell_struct, key_struct, obj_struct) = (shell.clone(), key.clone(), object.clone());
        let mut menu = menu
            .item(
                PopupMenuItem::new("Open Table")
                    .icon(open_icon)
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
            );
        if is_table {
            let (shell_imp, key_imp, obj_imp) = (shell.clone(), key.clone(), object.clone());
            menu = menu
                .separator()
                .item(
                    PopupMenuItem::new("Import data…")
                        .icon(IconName::Upload)
                        .disabled(read_only)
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
                .separator();
            for (label, icon, kind) in [
                ("Rename table…", IconName::Pencil, TableOpKind::Rename),
                ("Truncate table…", IconName::Eraser, TableOpKind::Truncate),
                ("Drop table…", IconName::Trash, TableOpKind::Drop),
            ] {
                let (shell_op, key_op, obj_op) = (shell.clone(), key.clone(), object.clone());
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .icon(icon)
                        .disabled(read_only)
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

fn retry_button(
    id: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    ghost_button(SharedString::from(id), "Retry", Some(IconName::RefreshCw)).on_click(on_click)
}

/// Inline error for a failed database list, with the SSH host-key prompt when applicable.
fn database_error(id: &str, err: &LoadError, cx: &Context<Shell>) -> Div {
    let p = palette(cx);
    let box_ = div().px_3().py_3().flex().flex_col().gap_2().text_xs();
    let retry = {
        let id = id.to_string();
        retry_button(
            format!("retry-databases-{id}"),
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
                    .text_sm()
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
                        Button::new("trust-host-key")
                            .label("Trust and connect")
                            .small()
                            .primary()
                            .on_click(trust),
                    )
                    .child(
                        Button::new("cancel-host-key")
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
                    .text_sm()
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
