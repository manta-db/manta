//! The sidebar tree: sections, connections, their databases and each database's objects as one
//! virtual list over `db_tree` rows. Rows reuse the Connections list and `database_panel` builders.

use manta_app::i18n::tr;
use manta_app::trf;
use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_org::{ConnectionFilter, SectionKind, build_sections};
use manta_app::db_tree::{
    DbExtras, NavKey, NavOutcome, RowKind, SectionInput, TreeInput, TreeRow, build_rows,
    changed_span, match_range, navigate, selection_fill,
};
use manta_app::explorer::{LoadError, Loadable, filter_explorer_tree, kind_heading};
use manta_app::grid::thousands;
use manta_app::state::TabKind;
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::chrome::{CornerExt as _, TypeStyleExt, ui_rem};
use manta_app::ui::components::icon_button;
use manta_app::ui::menu::{ContextMenuExt as _, DropdownMenuExt as _};
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_app::workspace_folders::worktree_folder_key;
use manta_core::connection::{AccessMode, WorktreeKey};
use manta_core::driver::DataModel;
use manta_core::keyvalue::KvBytes;

use super::Shell;
use super::database_panel::{
    INDENT, ObjectMenuCtx, count_label, kind_icon, linked_sql_folder_section, object_row,
    prompt_in_panel, routine_row, row, saved_queries, schema_context_menu, table_folders_section,
};
use super::explorer_pane::{
    approval_badge, database_error, render_header_menu, retry_button, section_connection_row,
    section_header,
};
use crate::views::routine_view::routine_icon;

/// Hover group of every tree row: its hover-only buttons show while the pointer is over it.
const ROW_GROUP: &str = "tree-row";

/// The 12px chevron column a tree row starts with; empty for leaves.
pub(super) fn tree_chevron(open: Option<bool>, color: u32) -> Div {
    div()
        .w(ui_rem(12.))
        .flex_none()
        .flex()
        .justify_center()
        .children(open.map(|open| {
            Icon::new(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(px(11.))
            .text_color(rgb(color))
        }))
}

/// `label` with its first match of `query` in `p.text` on a warning tint; plain without one.
pub(super) fn match_label(label: &str, query: &str, p: &Palette) -> StyledText {
    let text = StyledText::new(label.to_string());
    match match_range(label, query) {
        Some(range) => text.with_highlights([(
            range,
            HighlightStyle {
                color: Some(rgb(p.text).into()),
                background_color: Some(with_alpha(p.warning, 0.25).into()),
                ..Default::default()
            },
        )]),
        None => text,
    }
}

/// The tree as a virtual list and keyboard focus target; `Shell::sync_tree_rows` must have run
/// this frame.
pub(super) fn render_tree(shell: &Shell, cx: &mut Context<Shell>) -> AnyElement {
    div()
        .size_full()
        .track_focus(&shell.tree_focus)
        // Only the filter's `↓` focuses the tree; a press keeps focus where it is (rows take it
        // themselves, inline inputs keep theirs).
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_key_down(cx.listener(Shell::on_tree_key))
        .child(
            list(
                shell.tree_list.clone(),
                cx.processor(|this, ix: usize, window, cx| this.render_tree_row(ix, window, cx)),
            )
            .size_full(),
        )
        .into_any_element()
}

/// The section key of a row under database `key` (its id starts `{section}|{conn}|{db}|`).
fn section_of<'a>(id: &'a str, key: &WorktreeKey) -> &'a str {
    let mid = format!("|{}|{}|", key.connection_id, key.database);
    id.find(&mid).map_or("", |i| &id[..i])
}

/// The 1px guide line under the chevron of the ancestor at depth `depth` (row margin, padding
/// and half the chevron column in).
fn guide(depth: usize, p: &Palette) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(ui_rem(6. + 8. + INDENT * depth as f32 + 6.))
        .w(px(1.))
        .bg(rgb(p.border))
}

/// A muted one-line note (connecting, loading).
fn note(depth: usize, text: &'static str, p: &Palette) -> AnyElement {
    row(depth)
        .gap_1p5()
        .text_color(rgb(p.muted))
        .child(tree_chevron(None, p.muted))
        .child(text)
        .into_any_element()
}

/// A kind / routine-kind heading: uppercase `GroupLabel`, count chip, toggles its row; the
/// optional action shows on hover.
fn heading(
    r: &TreeRow,
    text: &str,
    shown: usize,
    total: usize,
    filtering: bool,
    action: Option<MantaButton>,
    cx: &Context<Shell>,
) -> AnyElement {
    let p = palette(cx);
    let id = r.id.clone();
    row(r.depth)
        .id("heading")
        .group(ROW_GROUP)
        .gap_1p5()
        .when(!filtering, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.toggle_tree_row(id.clone(), cx);
                }))
        })
        .child(tree_chevron(r.open, p.muted))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(count_label(
                    &text.to_uppercase(),
                    shown,
                    total,
                    filtering,
                    cx,
                )),
        )
        .children(action.map(|button| {
            div()
                .flex_none()
                .my(px(-2.))
                .invisible()
                .group_hover(ROW_GROUP, |s| s.visible())
                .child(button)
        }))
        .into_any_element()
}

/// The object of the active tab of `key`'s worktree, when `key` is the active database.
fn active_object<'a>(shell: &'a Shell, key: &WorktreeKey) -> Option<&'a str> {
    if shell.state.active_worktree_key() != Some(key) {
        return None;
    }
    let wt = shell.state.worktree(key)?;
    let id = wt.active_tab()?;
    match &wt.tabs.iter().find(|t| t.id == id)?.kind {
        TabKind::Table { object, .. }
        | TabKind::Schema { object }
        | TabKind::Document { object, .. }
        | TabKind::KeyValue {
            pattern: object, ..
        } => Some(object.as_str()),
        _ => None,
    }
}

impl Shell {
    /// Rebuilds `tree_rows` from the current state and query. The list is spliced only over the
    /// rows whose ids changed, so its scroll position survives expanding and loading.
    pub(super) fn sync_tree_rows(&mut self, cx: &App) {
        let Loadable::Ready(list) = &self.connections else {
            return;
        };
        let filter = ConnectionFilter {
            query: String::new(),
            favorites_only: self.ui_prefs.connection_view.favorites_only,
        };
        let sections = build_sections(list, &self.section_view(true), &filter);
        let meta = sections
            .iter()
            .map(|s| (s.key.clone(), (s.kind.clone(), s.items.len())))
            .collect();
        let extras = self.db_extras(cx);
        let query = self.conn_filter.read(cx).value().to_string();
        let input = TreeInput {
            sections: sections
                .into_iter()
                .map(|s| SectionInput {
                    collapsed: s.show_header && self.is_connection_group_collapsed(&s.key),
                    key: s.key,
                    title: s.title,
                    show_header: s.show_header,
                    conns: s.items,
                })
                .collect(),
            databases: &self.databases,
            objects: &self.objects,
            routines: &self.routines,
            extras: &extras,
        };
        let built = build_rows(&input, &self.tree_toggled, &query);
        if let Some((range, count)) = changed_span(&self.tree_rows, &built.rows) {
            self.tree_list.splice(range, count);
        }
        self.tree_rows = built.rows;
        let (selected, active) = (self.state.selected_connection(), self.state.active_worktree_key());
        let fill = selection_fill(&self.tree_rows, |kind| match kind {
            RowKind::Connection { conn_id, .. } => selected == Some(conn_id.as_str()),
            RowKind::Database { key, .. } => active == Some(key),
            RowKind::Object { key, object, .. } => active_object(self, key) == Some(object.as_str()),
            _ => false,
        });
        self.tree_fill = fill;
        self.tree_enter = built.enter_target;
        self.tree_sections = meta;
    }

    /// Saved queries, linked SQL files and table folders of every listed database.
    fn db_extras(&self, cx: &App) -> HashMap<WorktreeKey, DbExtras> {
        let library = self.library.read(cx).data();
        let mut out = HashMap::new();
        for (conn_id, dbs) in &self.databases {
            let Loadable::Ready(dbs) = dbs else {
                continue;
            };
            for db in dbs {
                let key = WorktreeKey::new(conn_id.clone(), db.clone());
                let fkey = worktree_folder_key(conn_id, db);
                let saved = library
                    .saved(&key)
                    .iter()
                    .map(|q| (q.id.clone(), q.name.clone()))
                    .collect();
                let mut linked_files: Vec<String> = self
                    .linked_sql_cache
                    .get(&fkey)
                    .map(|files| files.iter().map(|f| f.rel_path.clone()).collect())
                    .unwrap_or_default();
                // An empty entry keeps the block row for a linked folder with no files yet (and
                // an empty folder list while the first folder's name input is open); "" never
                // matches a filter.
                if linked_files.is_empty() && self.ui_prefs.linked_sql_folders.contains_key(&fkey) {
                    linked_files.push(String::new());
                }
                let mut folders: Vec<(String, Vec<String>)> = self
                    .ui_prefs
                    .table_folders
                    .get(&fkey)
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                    .unwrap_or_default();
                if folders.is_empty()
                    && self
                        .new_folder_input
                        .as_ref()
                        .is_some_and(|(k, ..)| *k == key)
                {
                    folders.push(Default::default());
                }
                out.insert(
                    key,
                    DbExtras {
                        saved,
                        linked_files,
                        folders,
                    },
                );
            }
        }
        out
    }

    /// Row `ix` of the tree with the guide lines of its ancestors and, while the tree has
    /// focus, the cursor ring.
    pub(super) fn render_tree_row(
        &mut self,
        ix: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(r) = self.tree_rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        let p = palette(cx);
        let body = self.tree_row_body(&r, &p, cx);
        let ring = self.tree_cursor.as_deref() == Some(r.id.as_str())
            && self.tree_focus.is_focused(window);
        let cursor_id = r.id.clone();
        div()
            .id(SharedString::from(r.id))
            .relative()
            .when(r.focusable, |d| {
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        this.tree_cursor = Some(cursor_id.clone());
                        // An inline input or button under the pointer took focus already.
                        if !window.default_prevented() {
                            this.tree_focus.focus(window, cx);
                        }
                        cx.notify();
                    }),
                )
            })
            .child(body)
            .children((1..r.depth).map(|depth| guide(depth, &p)))
            .when(ring, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(ui_rem(6.))
                        .right(ui_rem(6.))
                        .border_1()
                        .border_color(rgb(p.accent))
                        .corner_md(),
                )
            })
            .into_any_element()
    }

    /// Keys of the focused tree: `↑↓←→` move the cursor or open / close its row, `Enter` acts
    /// on it. Inline inputs inside the tree get their own keys (the tree is then not focused).
    fn on_tree_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tree_focus.is_focused(window) || ev.keystroke.modifiers.modified() {
            return;
        }
        let nav = match ev.keystroke.key.as_str() {
            "up" => NavKey::Up,
            "down" => NavKey::Down,
            "left" => NavKey::Left,
            "right" => NavKey::Right,
            "enter" => {
                let cursor = self.tree_cursor.as_deref();
                let row = self.tree_rows.iter().find(|r| Some(r.id.as_str()) == cursor);
                if let Some(r) = row.cloned() {
                    self.activate_tree_row(&r, cx);
                }
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        match navigate(&self.tree_rows, self.tree_cursor.as_deref(), nav) {
            NavOutcome::Focus(id) => self.move_tree_cursor(id, cx),
            NavOutcome::Toggle(id) => {
                // A query shows every match's ancestors open; closing one would only change
                // the stored expansion behind it.
                let filtering = !self.conn_filter.read(cx).value().trim().is_empty();
                let open = self.tree_rows.iter().find(|r| r.id == id).and_then(|r| r.open);
                if !(filtering && open == Some(true)) {
                    self.press_tree_chevron(&id, cx);
                }
            }
            NavOutcome::ToFilter => self
                .conn_filter
                .update(cx, |s, cx| s.focus(window, cx)),
            NavOutcome::Stay => {}
        }
    }

    /// Puts the cursor on row `id` and scrolls it into view.
    fn move_tree_cursor(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(ix) = self.tree_rows.iter().position(|r| r.id == id) {
            self.tree_list.scroll_to_reveal_item(ix);
        }
        self.tree_cursor = Some(id);
        cx.notify();
    }

    /// The filter's `↓`: focuses the tree with the cursor on its first row.
    pub(super) fn focus_tree_from_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let NavOutcome::Focus(id) = navigate(&self.tree_rows, None, NavKey::Down) {
            self.move_tree_cursor(id, cx);
            self.tree_focus.focus(window, cx);
        }
    }

    /// The filter's `Enter`: acts on the first matching object, else database, else connection.
    pub(super) fn activate_filter_target(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.tree_enter.and_then(|ix| self.tree_rows.get(ix)).cloned() {
            self.activate_tree_row(&r, cx);
        }
    }

    /// What a click on row `r` does; an object or routine selects its database first.
    fn activate_tree_row(&mut self, r: &TreeRow, cx: &mut Context<Self>) {
        let filtering = !self.conn_filter.read(cx).value().trim().is_empty();
        match &r.kind {
            RowKind::Section { key, .. } => self.toggle_connection_group(key.clone(), cx),
            // The filter's Enter always goes to the row; a plain click or Enter toggles an open one.
            RowKind::Connection { section, conn_id } if filtering => {
                self.click_connection(section, conn_id.clone(), cx)
            }
            RowKind::Connection { section, conn_id } => {
                self.press_connection(section, conn_id.clone(), cx)
            }
            RowKind::Database { section, key } if filtering => {
                self.click_database(section, key.clone(), cx)
            }
            RowKind::Database { section, key } => self.press_database(section, key.clone(), cx),
            RowKind::Object { key, object, .. } => {
                if self.ensure_worktree_active(key, cx) {
                    self.open_object(key, object.clone(), cx);
                }
            }
            RowKind::Routine { key, routine } => {
                if self.ensure_worktree_active(key, cx) {
                    self.open_routine(key, routine.clone(), cx);
                }
            }
            // Headings do not toggle while a query holds them open.
            RowKind::Schema { .. } | RowKind::Kind { .. } | RowKind::RoutineKind { .. }
                if !filtering =>
            {
                self.toggle_tree_row(r.id.clone(), cx)
            }
            _ => {}
        }
    }

    fn tree_row_body(&self, r: &TreeRow, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let query = self.conn_filter.read(cx).value().to_string();
        let filtering = !query.trim().is_empty();
        let depth = r.depth;
        let indent = || div().pl(ui_rem(INDENT * depth as f32));
        match &r.kind {
            RowKind::Section { key, title } => {
                let (kind, count) = self
                    .tree_sections
                    .get(key)
                    .cloned()
                    .unwrap_or((SectionKind::Ungrouped, 0));
                section_header(self, p, &kind, key, title, count, cx).into_any_element()
            }
            RowKind::Connection { section, conn_id } => match self.connection(conn_id) {
                Some(conn) => section_connection_row(self, p, section, conn, depth, r.open, cx),
                None => div().into_any_element(),
            },
            RowKind::Connecting { .. } => note(depth, tr("Connecting…"), p),
            RowKind::ConnError { conn_id } => match self.databases.get(conn_id) {
                // The center card carries the selected connection's prompt while nothing of it
                // is open there (`prompt_in_panel`); the tree then shows a one-line status.
                Some(Loadable::Failed(err))
                    if self.state.selected_connection() == Some(conn_id.as_str())
                        && !prompt_in_panel(
                            self.data_file_view.is_some(),
                            self.state
                                .active_worktree_key()
                                .is_some_and(|k| k.connection_id == *conn_id),
                        ) =>
                {
                    let label = match err {
                        LoadError::HostKeyUnknown { .. } => tr("SSH host key"),
                        _ => tr("Connection error"),
                    };
                    row(depth)
                        .gap_1p5()
                        .text_color(rgb(p.danger))
                        .child(tree_chevron(None, p.danger))
                        .child(Icon::new(IconName::CircleAlert).size(px(12.)).flex_none())
                        .child(label)
                        .into_any_element()
                }
                Some(Loadable::Failed(err)) => indent()
                    .child(database_error("tree", conn_id, err, cx))
                    .into_any_element(),
                _ => div().into_any_element(),
            },
            RowKind::Database { section, key } => self.tree_database_row(r, section, key, p, cx),
            RowKind::LoadingObjects { .. } => note(depth, tr("Loading objects…"), p),
            RowKind::ObjectsError { key } => {
                let err = match self.objects.get(key) {
                    Some(Loadable::Failed(err)) => err.to_string(),
                    _ => String::new(),
                };
                let target = key.clone();
                indent()
                    .child(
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
                                    .child(err),
                            )
                            .child(retry_button(
                                format!("retry-objects-{}", key.as_slug()),
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.reconnect(target.connection_id.clone(), cx);
                                }),
                            )),
                    )
                    .into_any_element()
            }
            RowKind::NoObjects { key } => {
                let conn = self.connection(&key.connection_id);
                let can_new_table = conn.is_some_and(|c| {
                    c.access_mode != AccessMode::ReadOnly
                        && c.engine.spec().features.supports_ddl_editor
                });
                let target = key.clone();
                row(depth)
                    .gap_1p5()
                    .text_color(rgb(p.muted))
                    .child(tree_chevron(None, p.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(tr("No tables or views")),
                    )
                    .when(can_new_table, |d| {
                        d.child(
                            icon_button("new-table-empty", IconName::Plus, tr("New table"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.focus.focus(window, cx);
                                    if this.ensure_worktree_active(&target, cx) {
                                        this.open_new_table(target.clone(), None, window, cx);
                                    }
                                })),
                        )
                    })
                    .into_any_element()
            }
            RowKind::RoutinesError { key } => {
                let err = match self.routines.get(key) {
                    Some(Loadable::Failed(err)) => err.to_string(),
                    _ => String::new(),
                };
                row(depth)
                    .gap_1p5()
                    .text_color(rgb(p.muted))
                    .child(tree_chevron(None, p.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(trf!("Couldn't load routines: {err}", err = err)),
                    )
                    .into_any_element()
            }
            RowKind::SavedQueries { key, .. } => {
                let saved: Vec<(String, String)> = self
                    .library
                    .read(cx)
                    .data()
                    .saved(key)
                    .iter()
                    .map(|q| (q.id.clone(), q.name.clone()))
                    .collect();
                let filtered = filter_explorer_tree(&query, &saved, &[], &[], &[]);
                indent()
                    .child(saved_queries(self, key, &filtered, r.id.clone(), cx))
                    .into_any_element()
            }
            RowKind::LinkedSql { section, key } => indent()
                .child(linked_sql_folder_section(self, key, &query, section, cx))
                .into_any_element(),
            RowKind::TableFolders { section, key } => indent()
                .child(table_folders_section(self, key, &query, section, cx))
                .into_any_element(),
            RowKind::Schema { key, schema } => {
                let id = r.id.clone();
                let schema_row = row(depth)
                    .id("schema")
                    .gap_1p5()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .when(!filtering, |d| {
                        d.cursor_pointer().on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.toggle_tree_row(id.clone(), cx);
                            },
                        ))
                    })
                    .child(tree_chevron(r.open, p.muted))
                    .child(
                        Icon::new(IconName::Layers)
                            .size(ui_rem(14.))
                            .text_color(rgb(p.muted)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(match_label(schema, &query, p)),
                    );
                let schema_engine = self
                    .connection(&key.connection_id)
                    .map(|c| c.engine)
                    .filter(|e| e.spec().sql.is_some());
                if let Some(engine) = schema_engine {
                    schema_row
                        .context_menu(schema_context_menu(
                            cx.entity().downgrade(),
                            key.clone(),
                            engine,
                            schema.clone(),
                        ))
                        .into_any_element()
                } else {
                    schema_row.into_any_element()
                }
            }
            RowKind::Kind {
                key,
                schema,
                kind,
                shown,
                total,
            } => {
                let can_new_table = self.connection(&key.connection_id).is_some_and(|c| {
                    c.access_mode != AccessMode::ReadOnly
                        && c.engine.spec().features.supports_ddl_editor
                });
                let new_table = (kind == "table" && can_new_table).then(|| {
                    let (target, schema) = (key.clone(), schema.clone());
                    icon_button("new-table", IconName::Plus, tr("New table"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.focus.focus(window, cx);
                            if this.ensure_worktree_active(&target, cx) {
                                this.open_new_table(target.clone(), schema.clone(), window, cx);
                            }
                        }))
                });
                heading(
                    r,
                    &kind_heading(kind),
                    *shown,
                    *total,
                    filtering,
                    new_table,
                    cx,
                )
            }
            RowKind::Object { .. } => self.tree_object_row(r, p, cx),
            RowKind::RoutineKind {
                kind, shown, total, ..
            } => heading(
                r,
                &kind_heading(kind.as_str()),
                *shown,
                *total,
                filtering,
                None,
                cx,
            ),
            RowKind::Routine { key, routine } => routine_row(
                row(depth).gap_1p5().child(tree_chevron(None, p.muted)),
                key,
                routine_icon(routine.kind),
                routine.clone(),
                &query,
                cx,
            ),
            RowKind::Footnote => div()
                .px(ui_rem(14.))
                .py_1()
                .type_role(TypeRole::Micro)
                .text_color(rgb(p.muted))
                .child(tr("Only searching open databases"))
                .into_any_element(),
        }
    }

    /// A database: chevron, icon, name, approvals, `N tabs` that gives way on hover to New query
    /// and `⋯`; the active one has an accent icon and medium weight, and the fill while nothing
    /// below it on the selection path shows (`selection_fill`).
    fn tree_database_row(
        &self,
        r: &TreeRow,
        section: &str,
        key: &WorktreeKey,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(conn) = self.connection(&key.connection_id) else {
            return div().into_any_element();
        };
        let query = self.conn_filter.read(cx).value().to_string();
        let active = self.state.active_worktree_key() == Some(key);
        let filled = self.tree_fill.contains(&r.id);
        let tabs = self
            .state
            .worktree(key)
            .map_or(0, |wt| wt.layouts().tabs().len());
        let badge = self.state.badge_count(key);
        let read_only = conn.access_mode == AccessMode::ReadOnly;
        let import_disabled = read_only || self.is_import_running(key);
        let menu = || {
            render_header_menu(
                cx.entity().downgrade(),
                conn.id.clone(),
                key.clone(),
                conn.engine,
                read_only,
                import_disabled,
            )
        };
        let row_id = r.id.clone();
        let chevron = tree_chevron(r.open, p.muted)
            .id("chevron")
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.press_tree_chevron(&row_id, cx);
            }));
        let (click_section, click_key, new_key) = (section.to_string(), key.clone(), key.clone());
        // Dim only what is known to be empty.
        let keys = self
            .key_counts
            .get(&key.connection_id)
            .map(|counts| counts.get(&key.database).copied().unwrap_or(0));
        let empty = keys == Some(0);
        let tabs_label = match tabs {
            0 => None,
            1 => Some(tr("1 tab").to_string()),
            n => Some(trf!("{n} tabs", n = n)),
        };
        row(r.depth)
            .id("database")
            .group(ROW_GROUP)
            .relative()
            .gap_1p5()
            .cursor_pointer()
            .when(filled, |d| d.bg(rgb(p.selected)))
            .when(!filled, |d| d.hover(|s| s.bg(rgb(p.hover))))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.tree_focus.focus(window, cx);
                this.press_database(&click_section, click_key.clone(), cx);
            }))
            .context_menu(menu())
            .child(chevron)
            .child(
                Icon::new(IconName::Database)
                    .size(ui_rem(14.))
                    .flex_none()
                    .text_color(rgb(if active { p.accent } else { p.muted }))
                    .when(empty && !active, |d| d.opacity(0.5)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(active, |d| {
                        d.font_weight(FontWeight::MEDIUM).text_color(rgb(p.text))
                    })
                    .when(empty && !active, |d| d.opacity(0.5))
                    .child(match_label(&key.database, &query, p)),
            )
            .when_some(keys.filter(|keys| *keys > 0), |d, keys| {
                d.child(
                    div()
                        .flex_none()
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child(thousands(keys)),
                )
            })
            .when(badge > 0, |d| d.child(approval_badge(p, badge)))
            .child(
                // `N tabs` and the hover buttons share this slot.
                div()
                    .relative()
                    .flex_none()
                    .h_full()
                    .min_w(ui_rem(44.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .when_some(tabs_label, |d, label| {
                        d.child(
                            div()
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .group_hover(ROW_GROUP, |s| s.invisible())
                                .child(label),
                        )
                    })
                    .child(
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .bottom_0()
                            .flex()
                            .items_center()
                            .invisible()
                            .group_hover(ROW_GROUP, |s| s.visible())
                            .child(
                                icon_button("new-query", IconName::Plus, tr("New query"))
                                    .size(ButtonSize::IconSm)
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.focus.focus(window, cx);
                                            if this.ensure_worktree_active(&new_key, cx) {
                                                this.open_query(cx);
                                            }
                                        },
                                    )),
                            )
                            .child(
                                icon_button("actions", IconName::Ellipsis, tr("Database actions"))
                                    .size(ButtonSize::IconSm)
                                    .dropdown_menu(menu()),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// An object row with hover Open Data / Open Structure on tables and views.
    fn tree_object_row(&self, r: &TreeRow, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let RowKind::Object {
            key,
            name,
            object,
            kind,
            ..
        } = &r.kind
        else {
            return div().into_any_element();
        };
        let Some(conn) = self.connection(&key.connection_id) else {
            return div().into_any_element();
        };
        let query = self.conn_filter.read(cx).value().to_string();
        let label = match conn.engine.spec().data_model {
            // As in the key list, because a line break would need a second line.
            DataModel::KeyValue => KvBytes(name.as_bytes().into()).display(),
            DataModel::Tabular | DataModel::Document => name.to_string(),
        };
        let is_table = kind == "table";
        let hover = (is_table || kind.contains("view")).then(|| {
            let (data_key, data_obj) = (key.clone(), object.to_string());
            let (struct_key, struct_obj) = (key.clone(), object.to_string());
            div()
                .flex_none()
                .flex()
                .items_center()
                .my(px(-2.))
                .invisible()
                .group_hover(ROW_GROUP, |s| s.visible())
                .child(
                    icon_button("open-data", IconName::Rows3, tr("Open Data"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.focus.focus(window, cx);
                            if this.ensure_worktree_active(&data_key, cx) {
                                this.open_object(&data_key, data_obj.clone(), cx);
                            }
                        })),
                )
                .child(
                    icon_button(
                        "open-structure",
                        IconName::Columns3Cog,
                        tr("Open Structure"),
                    )
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.focus.focus(window, cx);
                            if this.ensure_worktree_active(&struct_key, cx) {
                                this.open_object_structure(
                                    struct_key.clone(),
                                    struct_obj.clone(),
                                    window,
                                    cx,
                                );
                            }
                        },
                    )),
                )
        });
        object_row(
            row(r.depth)
                .group(ROW_GROUP)
                .gap_1p5()
                .child(tree_chevron(None, p.muted)),
            &label,
            &query,
            active_object(self, key) == Some(object.as_str()),
            hover,
            ObjectMenuCtx {
                key: key.clone(),
                section: section_of(&r.id, key).to_string(),
                engine: conn.engine,
                object: object.to_string(),
                open_icon: kind_icon(kind),
                is_table,
                read_only: conn.access_mode == AccessMode::ReadOnly,
                has_focus: self
                    .state
                    .worktree(key)
                    .is_some_and(|wt| wt.active_tab().is_some()),
            },
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use manta_app::db_tree::{RowKind, TreeRow};
    use manta_core::connection::WorktreeKey;

    use super::{changed_span, section_of};

    fn rows(ids: &[&str]) -> Vec<TreeRow> {
        ids.iter()
            .map(|id| TreeRow {
                id: id.to_string(),
                depth: 0,
                kind: RowKind::Footnote,
                open: None,
                focusable: false,
            })
            .collect()
    }

    #[test]
    fn changed_span_covers_only_the_rows_that_changed() {
        let old = rows(&["a", "b", "c"]);
        assert_eq!(changed_span(&old, &rows(&["a", "b", "c"])), None);
        // Expanding `b` inserts its children after it.
        assert_eq!(
            changed_span(&old, &rows(&["a", "b", "b1", "b2", "c"])),
            Some((2..2, 2))
        );
        // Collapsing it removes them again.
        assert_eq!(
            changed_span(&rows(&["a", "b", "b1", "c"]), &old),
            Some((2..3, 0))
        );
        assert_eq!(changed_span(&old, &rows(&["x"])), Some((0..3, 1)));
        assert_eq!(changed_span(&[], &rows(&["a"])), Some((0..0, 1)));
    }

    #[test]
    fn section_of_reads_the_section_prefix() {
        let key = WorktreeKey::new("c1", "shop");
        assert_eq!(section_of("group:a|b|c1|shop|o:t", &key), "group:a|b");
        assert_eq!(
            section_of("__favorites__|c1|shop|s:public|o:t", &key),
            "__favorites__"
        );
    }
}
