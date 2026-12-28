//! Row builders for a database's objects in the sidebar tree (Saved queries, linked SQL folder,
//! table folders, schemas, objects, routines) and their context menus.
use manta_app::i18n::tr;
use manta_app::trf;
use gpui_kit::assets::IconName;
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use gpui_kit::component::input::Input;
use manta_app::ui::menu::{ContextMenuExt as _, Menu, MenuItem};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt, ui_rem};
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_app::ui::tokens::{ROW_HEIGHT, TypeRole};
use manta_core::connection::WorktreeKey;
use manta_core::driver::RoutineInfo;

use std::collections::HashSet;

use manta_app::explorer::FilteredExplorer;
use manta_app::grid::split_object_ref;
use manta_app::state::SplitSide;
use super::workspace_pane::DraggedObject;
use manta_app::document::{DocumentSubTab, format_mql_collection_ref};
use manta_app::table_ops::TableOpKind;
use manta_core::connection::EngineKind;
use manta_core::driver::DataModel;
use manta_core::keyvalue::KvBytes;
use manta_drivers::sql_util::quote_qualified;

use super::Shell;
use super::db_tree_view::match_label;
use manta_app::ui::components::{COUNT_CHIP_ALPHA, ghost_button, icon_button, section_label};

pub(super) const INDENT: f32 = 12.;

/// Runs `act` on the shell once `key` is the active database (a tree action in another database
/// selects it first); skips it when the select is refused (modal, dirty data file).
pub(super) fn in_db(
    shell: &WeakEntity<Shell>,
    key: &WorktreeKey,
    cx: &mut App,
    act: impl FnOnce(&mut Shell, &mut Context<Shell>),
) {
    shell
        .update(cx, |this, cx| {
            if this.ensure_worktree_active(key, cx) {
                act(this, cx);
            }
        })
        .ok();
}

/// A failed connection's prompt (host-key trust, retry) draws under its row in the sidebar tree
/// only while the center shows something else (an open database of that connection, or a data
/// file); otherwise the center card carries it and the tree shows a one-line status.
pub(super) fn prompt_in_panel(data_file_open: bool, owns_active: bool) -> bool {
    data_file_open || owns_active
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
    let label = count_label(text, shown, total, query_active, cx);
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
                    this.toggle_tree_row(toggle_key.clone(), cx);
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

/// A heading's `GroupLabel` text with its count chip: `shown/total` while a filter hides some.
pub(super) fn count_label(
    text: &str,
    shown: usize,
    total: usize,
    query_active: bool,
    cx: &App,
) -> Div {
    if !(query_active && shown != total) {
        return section_label(text, Some(total), cx);
    }
    let p = palette(cx);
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
}

/// The Saved queries heading (opening on `collapse_key`) and its rows.
pub(super) fn saved_queries(
    shell: &Shell,
    key: &WorktreeKey,
    filtered: &FilteredExplorer,
    collapse_key: String,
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
                            .child(tr("Delete?")),
                    )
                    .child(
                        MantaButton::new(SharedString::from(format!("saved-delete-yes-{slug}")))
                            .label(tr("Yes"))
                            .danger()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.delete_saved_query(&yes, &no, cx);
                            })),
                    )
                    .child(
                        MantaButton::new(SharedString::from(format!("saved-delete-no-{slug}")))
                            .label(tr("No"))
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
                    if this.ensure_worktree_active(&open_key, cx) {
                        this.open_saved_query(&open_key, &open_id, cx);
                    }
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
                                tr("Delete saved query"),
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
    let collapsed = !filtered.query_active && !shell.tree_node_open(&collapse_key);
    div()
        .child(section_count_heading(
            collapse_key,
            collapsed,
            0,
            tr("Saved queries"),
            rows.len(),
            total,
            filtered.query_active,
            None,
            cx,
        ))
        .when(!collapsed, |d| d.children(rows))
}

pub(super) fn kind_icon(kind: &str) -> IconName {
    if kind.contains("view") {
        IconName::Eye
    } else if kind == "keyspace" {
        IconName::Key
    } else {
        IconName::Table
    }
}

/// A schema row's right-click menu (for SQL/tabular engines); each action selects `key` first.
pub(super) fn schema_context_menu(
    shell: WeakEntity<Shell>,
    key: WorktreeKey,
    engine: EngineKind,
    schema: String,
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
    move |mut menu, _, cx| {
        let spec = engine.spec();
        let features = spec.features;
        let (weak_er, wk_er, sc_er) = (shell.clone(), key.clone(), schema.clone());
        let (weak_compare, wk_compare, sc_compare) = (shell.clone(), key.clone(), schema.clone());
        let (weak_dup, wk_dup, sc_dup) = (shell.clone(), key.clone(), schema.clone());
        if spec.data_model == DataModel::Tabular {
            menu = menu.item(
                MenuItem::new(tr("View ER Diagram"))
                    .icon(IconName::Network)
                    .on_click(move |_, window, cx| {
                        in_db(&weak_er, &wk_er, cx, |this, cx| {
                            this.focus.focus(window, cx);
                            this.open_er_diagram(wk_er.clone(), Some(sc_er.clone()), window, cx);
                        });
                    }),
            );
        }
        if features.supports_schema_sync || features.supports_row_sync {
            menu = menu.item(
                MenuItem::new(if manta_app::license::is_pro(cx) {
                    tr("Compare & Sync…")
                } else {
                    tr("Compare & Sync… · Pro")
                })
                .icon(IconName::GitCompare)
                .on_click(move |_, window, cx| {
                    in_db(&weak_compare, &wk_compare, cx, |this, cx| {
                        this.focus.focus(window, cx);
                        this.open_compare_sync(
                            wk_compare.clone(),
                            Some(sc_compare.clone()),
                            window,
                            cx,
                        );
                    });
                }),
            );
        }
        if features.supports_transfer {
            menu = menu.item(
                MenuItem::new(tr("Duplicate / Transfer Tables…"))
                    .icon(IconName::Copy)
                    .on_click(move |_, window, cx| {
                        in_db(&weak_dup, &wk_dup, cx, |this, cx| {
                            this.focus.focus(window, cx);
                            this.open_database_transfer_dialog(
                                wk_dup.clone(),
                                Some(sc_dup.clone()),
                                window,
                                cx,
                            );
                        });
                    }),
            );
        }
        menu
    }
}

/// A routine row on `base`: icon, name with signature / table, click to open, routine menu.
pub(super) fn routine_row(
    base: Div,
    key: &WorktreeKey,
    icon: IconName,
    routine: RoutineInfo,
    query: &str,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = palette(cx);
    let suffix = match (&routine.signature, &routine.table) {
        (Some(sig), _) if !sig.is_empty() => Some(format!("({sig})")),
        (_, Some(table)) => Some(format!(" {}", trf!("on {table}", table = table))),
        _ => None,
    };
    let target = key.clone();
    let open = routine.clone();
    base.id(SharedString::from(format!(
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
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(match_label(&routine.name, query, &p)),
                )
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
            this.tree_focus.focus(window, cx);
            if this.ensure_worktree_active(&target, cx) {
                this.open_routine(&target, open.clone(), cx);
            }
        }))
        .context_menu(routine_context_menu(
            cx.entity().downgrade(),
            key.clone(),
            routine,
            icon,
        ))
        .into_any_element()
}

pub(super) fn routine_context_menu(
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
            MenuItem::new(tr("Open"))
                .icon(open_icon)
                .on_click(move |_, window, cx| {
                    in_db(&shell_open, &key_open, cx, |this, cx| {
                        this.focus.focus(window, cx);
                        this.open_routine(&key_open, r_open.clone(), cx);
                    });
                }),
        )
        .item(
            MenuItem::new(tr("Open in Query"))
                .icon(IconName::SquareCode)
                .on_click(move |_, _, cx| {
                    in_db(&shell_query, &key_query, cx, |this, cx| {
                        let key = key_query.clone();
                        this.with_routine_ddl(
                            &key_query,
                            r_query.clone(),
                            move |this, ddl, cx| this.open_query_with(&key, ddl, None, None, cx),
                            cx,
                        );
                    });
                }),
        )
        .separator()
        .item(
            MenuItem::new(tr("Copy name"))
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                }),
        )
        .item(
            MenuItem::new(tr("Copy DDL"))
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    in_db(&shell_ddl, &key_ddl, cx, |this, cx| {
                        this.with_routine_ddl(
                            &key_ddl,
                            r_ddl.clone(),
                            |_, ddl, cx| cx.write_to_clipboard(ClipboardItem::new_string(ddl)),
                            cx,
                        );
                    });
                }),
        )
    }
}

/// An object row on `base`: icon, name (highlighted when it is the active tab's object), drag
/// payload, click to open its data and the object menu; acting selects its database first.
/// `trailing` goes after the name.
pub(super) fn object_row(
    base: Div,
    name: &str,
    query: &str,
    is_active: bool,
    trailing: Option<Div>,
    ctx: ObjectMenuCtx,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = palette(cx);
    let (icon, target, object) = (ctx.open_icon, ctx.key.clone(), ctx.object.clone());
    let payload = DraggedObject {
        key: ctx.key.clone(),
        object: ctx.object.clone(),
        icon,
    };
    base.id(SharedString::from(format!(
        "object-{}-{}",
        ctx.key.as_slug(),
        ctx.object
    )))
    .cursor_pointer()
    .when(is_active, |r| r.bg(rgb(p.selected)))
    .when(!is_active, |r| r.hover(|s| s.bg(rgb(p.hover))))
    .child(
        Icon::new(icon)
            .size(ui_rem(14.))
            .text_color(rgb(if is_active { p.accent } else { p.muted })),
    )
    .child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .when(is_active, |d| {
                d.font_weight(FontWeight::SEMIBOLD).text_color(rgb(p.text))
            })
            .child(match_label(name, query, &p)),
    )
    .children(trailing)
    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
        this.tree_focus.focus(window, cx);
        if this.ensure_worktree_active(&target, cx) {
            this.open_object(&target, object.clone(), cx);
        }
    }))
    .on_drag(payload, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
    .context_menu(object_context_menu(cx.entity().downgrade(), ctx))
    .into_any_element()
}

pub(super) struct ObjectMenuCtx {
    pub key: WorktreeKey,
    /// Sidebar section of the row: inline editors draw only there.
    pub section: String,
    pub engine: EngineKind,
    pub object: String,
    pub open_icon: IconName,
    pub is_table: bool,
    pub read_only: bool,
    /// Whether a pane is focused, so a table can open beside it.
    pub has_focus: bool,
}

pub(super) fn object_context_menu(
    shell: WeakEntity<Shell>,
    ctx: ObjectMenuCtx,
) -> impl Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu + 'static {
    move |menu, _, cx| {
        let ObjectMenuCtx {
            key,
            section,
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
        let data_model = engine.spec().data_model;
        let is_document = data_model == DataModel::Document;
        let open_label = match data_model {
            DataModel::Tabular => tr("Open Data"),
            DataModel::Document => tr("Open Documents"),
            DataModel::KeyValue => tr("Open Keys"),
        };

        let mut menu = menu
            .item(
                MenuItem::new(open_label)
                    .icon(*open_icon)
                    .on_click(move |_, window, cx| {
                        in_db(&shell_open, &key_open, cx, |this, cx| {
                            this.focus.focus(window, cx);
                            this.open_object(&key_open, obj_open.clone(), cx);
                        });
                    }),
            )
            .item(
                MenuItem::new(tr("Open Beside Focused Pane"))
                    .icon(IconName::Columns2)
                    .disabled(!*has_focus)
                    .on_click(move |_, window, cx| {
                        in_db(&shell_beside, &key_beside, cx, |this, cx| {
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
                        });
                    }),
            );
        match data_model {
            DataModel::Document => {
                for (label, icon, sub_tab) in [
                    (tr("Manage Indexes"), IconName::Key, DocumentSubTab::Indexes),
                    (tr("Analyze Schema"), IconName::Search, DocumentSubTab::Schema),
                    (tr("New Aggregation"), IconName::Braces, DocumentSubTab::Aggregations),
                ] {
                    let (sh, wk, ob) = (shell.clone(), key.clone(), object.clone());
                    menu = menu.item(MenuItem::new(label).icon(icon).on_click(
                        move |_, window, cx| {
                            in_db(&sh, &wk, cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.open_document_sub_tab(wk.clone(), ob.clone(), sub_tab, window, cx);
                            });
                        },
                    ));
                }
                menu = menu.item(
                    MenuItem::new(tr("New Query"))
                        .icon(IconName::SquareCode)
                        .on_click(move |_, _, cx| {
                            in_db(&shell_query, &key_query, cx, |this, cx| {
                                let mql = format!(
                                    "{}.find({{}}).limit(100)\n",
                                    format_mql_collection_ref(&obj_query)
                                );
                                this.open_query_with(&key_query, mql, None, None, cx);
                            });
                        }),
                );
            }
            DataModel::KeyValue => {
                menu = menu.item(
                    MenuItem::new(tr("New Query"))
                        .icon(IconName::SquareCode)
                        .on_click(move |_, _, cx| {
                            in_db(&shell_query, &key_query, cx, |this, cx| {
                                let pattern = KvBytes(obj_query.clone().into_bytes()).to_token();
                                let scan = format!("SCAN 0 MATCH {pattern} COUNT 100");
                                this.open_query_with(&key_query, scan, None, None, cx);
                            });
                        }),
                );
                let (sh, wk, ob) = (shell.clone(), key.clone(), object.clone());
                menu = menu.separator().item(
                    MenuItem::new(tr("Export…"))
                        .icon(IconName::Download)
                        .on_click(move |_, window, cx| {
                            in_db(&sh, &wk, cx, |this, cx| {
                                this.export_table(wk.clone(), ob.clone(), window, cx);
                            });
                        }),
                );
            }
            DataModel::Tabular => {
                menu = menu.item(
                    MenuItem::new(tr("Open Structure"))
                        .icon(IconName::TableProperties)
                        .on_click(move |_, window, cx| {
                            in_db(&shell_struct, &key_struct, cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.open_object_structure(
                                    key_struct.clone(),
                                    obj_struct.clone(),
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
                if engine.spec().sql.is_some() {
                    menu = menu.item(
                        MenuItem::new(tr("New Query"))
                            .icon(IconName::SquareCode)
                            .on_click(move |_, _, cx| {
                                in_db(&shell_query, &key_query, cx, |this, cx| {
                                    let (schema, name) = split_object_ref(engine, &obj_query);
                                    let qualified = quote_qualified(engine, schema, name);
                                    let sql = format!("SELECT * FROM {qualified} LIMIT 100;\n");
                                    this.open_query_with(&key_query, sql, None, None, cx);
                                });
                            }),
                    );
                }
            }
        }
        if *is_table {
            let features = engine.spec().features;
            let (shell_exp, key_exp, obj_exp) = (shell.clone(), key.clone(), object.clone());
            let (shell_imp, key_imp, obj_imp) = (shell.clone(), key.clone(), object.clone());
            menu = menu.separator().item(
                MenuItem::new(if is_document {
                    tr("Export Collection…")
                } else {
                    tr("Export Table…")
                })
                .icon(IconName::Download)
                .on_click(move |_, window, cx| {
                    in_db(&shell_exp, &key_exp, cx, |this, cx| {
                        this.export_table(key_exp.clone(), obj_exp.clone(), window, cx);
                    });
                }),
            );
            if features.supports_sql_import {
                menu = menu.item(
                    MenuItem::new(tr("Import data…"))
                        .icon(IconName::Upload)
                        .disabled(*read_only)
                        .on_click(move |_, window, cx| {
                            in_db(&shell_imp, &key_imp, cx, |this, cx| {
                                this.start_import_picker(
                                    key_imp.clone(),
                                    Some(obj_imp.clone()),
                                    false,
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
            }
            if features.supports_transfer {
                menu = menu.item({
                    let (shell_cp, key_cp, obj_cp) = (shell.clone(), key.clone(), object.clone());
                    MenuItem::new(tr("Copy table to…"))
                        .icon(IconName::ArrowLeftRight)
                        .on_click(move |_, window, cx| {
                            in_db(&shell_cp, &key_cp, cx, |this, cx| {
                                this.open_transfer_dialog(
                                    key_cp.clone(),
                                    obj_cp.clone(),
                                    window,
                                    cx,
                                );
                            });
                        })
                });
            }
            menu = menu.separator();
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
                let label = trf!("Folder: {folder}", folder = folder);
                menu = menu.item(
                    MenuItem::new(label)
                        .icon(IconName::Folder)
                        .on_click(move |_, _, cx| {
                            in_db(&shell_f, &key_f, cx, |this, cx| {
                                this.assign_table_folder(
                                    &key_f,
                                    folder.clone(),
                                    obj_f.clone(),
                                    cx,
                                );
                            });
                        }),
                );
            }
            {
                let (shell_nf, key_nf, obj_nf) = (shell.clone(), key.clone(), object.clone());
                let section_nf = section.clone();
                menu = menu.item(
                    MenuItem::new(tr("New folder…"))
                        .icon(IconName::Plus)
                        .on_click(move |_, window, cx| {
                            in_db(&shell_nf, &key_nf, cx, |this, cx| {
                                this.start_new_table_folder(
                                    key_nf.clone(),
                                    obj_nf.clone(),
                                    section_nf.clone(),
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
            }
            if in_any_folder {
                let (shell_rm, key_rm, obj_rm) = (shell.clone(), key.clone(), object.clone());
                menu = menu.item(
                    MenuItem::new(tr("Remove from folder"))
                        .icon(IconName::FolderOpen)
                        .on_click(move |_, _, cx| {
                            in_db(&shell_rm, &key_rm, cx, |this, cx| {
                                this.remove_table_folder_object(&key_rm, obj_rm.clone(), cx);
                            });
                        }),
                );
            }
            menu = menu.separator();
            let lifecycle_items = if is_document {
                [
                    (tr("Rename collection…"), IconName::Pencil, TableOpKind::Rename),
                    (tr("Empty collection…"), IconName::Eraser, TableOpKind::Truncate),
                    (tr("Drop collection…"), IconName::Trash, TableOpKind::Drop),
                ]
            } else {
                [
                    (tr("Rename table…"), IconName::Pencil, TableOpKind::Rename),
                    (tr("Truncate table…"), IconName::Eraser, TableOpKind::Truncate),
                    (tr("Drop table…"), IconName::Trash, TableOpKind::Drop),
                ]
            };
            for (label, icon, kind) in lifecycle_items {
                let (shell_op, key_op, obj_op) = (shell.clone(), key.clone(), object.clone());
                menu = menu.item(
                    MenuItem::new(label)
                        .icon(icon)
                        .disabled(*read_only)
                        .on_click(move |_, window, cx| {
                            in_db(&shell_op, &key_op, cx, |this, cx| {
                                this.open_table_op(
                                    kind,
                                    key_op.clone(),
                                    obj_op.clone(),
                                    window,
                                    cx,
                                );
                            });
                        }),
                );
            }
        }
        menu
    }
}

/// The linked SQL folder of `key` (or the Link button when none); its new-file input draws
/// only in `section`.
pub(super) fn linked_sql_folder_section(
    shell: &Shell,
    key: &WorktreeKey,
    tree_query: &str,
    section: &str,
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
            ghost_button("explorer-link-sql-folder", tr("Link SQL folder…"), Some(IconName::Folder))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.link_sql_folder_picker(link_key.clone(), window, cx);
                })),
        );
    };

    let folder_title = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(tr("SQL Folder"));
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
        .is_some_and(|(k, sec, _, _)| k == key && sec == section);
    let force_expand = !q.is_empty() || has_new_sql_input;
    let collapse_key = format!("linked-sql:{}", key.as_slug());
    let collapsed = !force_expand && !shell.tree_node_open(&collapse_key);
    let toggle_key = collapse_key;
    let (new_key, new_section) = (key.clone(), section.to_string());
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
                    this.toggle_tree_row(toggle_key.clone(), cx);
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
                .child(section_label(&trf!("SQL · {folder}", folder = folder_title), Some(visible.len()), cx)),
        )
        .child(
            icon_button("linked-sql-new", IconName::Plus, tr("New .sql file"))
                .size(ButtonSize::IconSm)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    if !this.ensure_worktree_active(&new_key, cx) {
                        return;
                    }
                    this.start_new_linked_sql_file(
                        new_key.clone(),
                        new_section.clone(),
                        window,
                        cx,
                    );
                })),
        )
        .child(
            icon_button(
                "linked-sql-refresh",
                IconName::RefreshCw,
                tr("Refresh linked SQL folder"),
            )
            .size(ButtonSize::IconSm)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.refresh_linked_sql_folder(&refresh_key, cx);
            })),
        )
        .child(
            icon_button("linked-sql-unlink", IconName::Close, tr("Unlink SQL folder"))
                .size(ButtonSize::IconSm)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.unlink_sql_folder(&unlink_key, cx);
                })),
        );

    let new_sql_row = shell
        .new_sql_input
        .as_ref()
        .filter(|(k, sec, _, _)| k == key && sec == section)
        .map(|(_, _, input, _)| {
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
                    icon_button("linked-sql-new-ok", IconName::Check, tr("Create"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.confirm_new_linked_sql_file(window, cx);
                        })),
                )
                .child(
                    icon_button("linked-sql-new-cancel", IconName::Close, tr("Cancel"))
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
                    if this.ensure_worktree_active(&open_key, cx) {
                        this.open_linked_sql_file(&open_key, open_path.clone(), cx);
                    }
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
                            .child(tr("No .sql files in folder")),
                    )
                })
                .children(rows)
        })
}

/// The virtual table folders of `key`; the new-folder input draws only in `section`.
pub(super) fn table_folders_section(
    shell: &Shell,
    key: &WorktreeKey,
    tree_query: &str,
    section: &str,
    cx: &Context<Shell>,
) -> Div {
    let p = palette(cx);
    let fkey =
        manta_app::workspace_folders::worktree_folder_key(&key.connection_id, &key.database);
    let new_folder_row = shell
        .new_folder_input
        .as_ref()
        .filter(|(k, _, sec, _, _)| k == key && sec == section)
        .map(|(_, obj, _, input, _)| {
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
                        .child(trf!("New folder for {table}:", table = obj)),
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
                            icon_button("new-folder-ok", IconName::Check, tr("Create"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.confirm_new_table_folder(window, cx);
                                })),
                        )
                        .child(
                            icon_button("new-folder-cancel", IconName::Close, tr("Cancel"))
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
        let folder_collapsed = q.is_empty() && !shell.tree_node_open(&folder_collapse_key);
        let toggle_folder_key = folder_collapse_key;
        let header = row(0)
            .id(SharedString::from(format!("table-folder-{folder_name}")))
            .gap_1p5()
            .when(q.is_empty(), |r| {
                r.cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_tree_row(toggle_folder_key.clone(), cx);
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
                        tr("Delete?"),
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
                        tr("Delete virtual folder"),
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
                        if this.ensure_worktree_active(&open_key, cx) {
                            this.open_object(&open_key, open_obj.clone(), cx);
                        }
                    }))
                    .context_menu(move |menu, _, _| {
                        let sw = shell_weak.clone();
                        let ck = ctx_key.clone();
                        let co = ctx_obj.clone();
                        menu.item(
                            MenuItem::new(tr("Remove from folder"))
                                .icon(IconName::FolderOpen)
                                .on_click(move |_, _, cx| {
                                    in_db(&sw, &ck, cx, |this, cx| {
                                        this.remove_table_folder_object(&ck, co.clone(), cx);
                                    });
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
                                    tr("Remove from folder"),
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
        !query_active && new_folder_row.is_none() && !shell.tree_node_open(&collapse_key);
    div()
        .child(section_count_heading(
            collapse_key,
            collapsed,
            0,
            tr("Folders"),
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
