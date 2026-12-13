//! GPUI-free model of the sidebar tree: connection -> database -> objects, flattened to rows.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::driver::{RoutineInfo, RoutineKind};

use crate::explorer::{
    Loadable, SchemaGroup, filter_explorer_tree, group_routines, shows_schema_level, tree_schemas,
};
use crate::grid::object_ref;

pub struct SectionInput<'a> {
    pub key: String,
    pub title: String,
    pub show_header: bool,
    pub collapsed: bool,
    pub conns: Vec<&'a ConnectionConfig>,
}

/// Per-database rows that do not come from the driver.
#[derive(Debug, Clone, Default)]
pub struct DbExtras {
    /// `(id, name)`.
    pub saved: Vec<(String, String)>,
    /// Relative paths.
    pub linked_files: Vec<String>,
    /// `(folder, object refs)`.
    pub folders: Vec<(String, Vec<String>)>,
}

pub struct TreeInput<'a> {
    pub sections: Vec<SectionInput<'a>>,
    pub databases: &'a HashMap<String, Loadable<Vec<String>>>,
    pub objects: &'a HashMap<WorktreeKey, Loadable<Vec<SchemaGroup>>>,
    pub routines: &'a HashMap<WorktreeKey, Loadable<Vec<RoutineInfo>>>,
    pub extras: &'a HashMap<WorktreeKey, DbExtras>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKind {
    Section {
        key: String,
        title: String,
    },
    Connection {
        section: String,
        conn_id: String,
    },
    Connecting {
        conn_id: String,
    },
    ConnError {
        conn_id: String,
    },
    Database {
        section: String,
        key: WorktreeKey,
    },
    LoadingObjects {
        key: WorktreeKey,
    },
    ObjectsError {
        key: WorktreeKey,
    },
    NoObjects {
        key: WorktreeKey,
    },
    /// Objects loaded but routines failed; after the database's object rows.
    RoutinesError {
        key: WorktreeKey,
    },
    SavedQueries {
        section: String,
        key: WorktreeKey,
    },
    LinkedSql {
        section: String,
        key: WorktreeKey,
    },
    TableFolders {
        section: String,
        key: WorktreeKey,
    },
    Schema {
        key: WorktreeKey,
        schema: String,
    },
    Kind {
        key: WorktreeKey,
        schema: Option<String>,
        kind: String,
        shown: usize,
        total: usize,
    },
    Object {
        key: WorktreeKey,
        schema: Option<String>,
        name: String,
        object: String,
        kind: String,
    },
    RoutineKind {
        key: WorktreeKey,
        schema: Option<String>,
        kind: RoutineKind,
        shown: usize,
        total: usize,
    },
    Routine {
        key: WorktreeKey,
        routine: RoutineInfo,
    },
    Footnote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub id: String,
    pub depth: usize,
    pub kind: RowKind,
    /// `None` = leaf, block or note.
    pub open: Option<bool>,
    pub focusable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeRows {
    pub rows: Vec<TreeRow>,
    pub enter_target: Option<usize>,
}

/// Connections, databases, sequence headings and saved queries start closed; ids with no `|`
/// (not tree rows, e.g. the old panel's keys) start open.
// shortcut: counts `|` to tell connection/database ids from deeper ones (group section keys
// carry no `|`), so a database name containing `|` misclassifies; upgrade by passing the row
// kind instead of the id.
pub fn default_open(id: &str) -> bool {
    if id.starts_with("sec:") {
        return true;
    }
    if (1..=2).contains(&id.matches('|').count()) {
        return false;
    }
    if id.ends_with("|saved") {
        return false;
    }
    !id.rsplit_once("|r:")
        .is_some_and(|(_, tail)| tail.ends_with(":sequence"))
}

pub fn is_open(id: &str, toggled: &HashSet<String>) -> bool {
    default_open(id) ^ toggled.contains(id)
}

pub fn build_rows(input: &TreeInput<'_>, toggled: &HashSet<String>, query: &str) -> TreeRows {
    let needle = query.trim().to_lowercase();
    let mut b = Builder {
        input,
        toggled,
        needle,
        rows: Vec::new(),
    };
    for section in &input.sections {
        b.section(section);
    }
    let filtering = !b.needle.is_empty();
    let mut rows = b.rows;
    let mut enter_target = None;
    if filtering && !rows.is_empty() {
        let first = |f: fn(&RowKind) -> bool| rows.iter().position(|r| f(&r.kind));
        enter_target = first(|k| matches!(k, RowKind::Object { .. }))
            .or_else(|| first(|k| matches!(k, RowKind::Database { .. })))
            .or_else(|| first(|k| matches!(k, RowKind::Connection { .. })));
        rows.push(TreeRow {
            id: "footnote".into(),
            depth: 0,
            kind: RowKind::Footnote,
            open: None,
            focusable: false,
        });
    }
    TreeRows { rows, enter_target }
}

struct Builder<'a, 'i> {
    input: &'a TreeInput<'i>,
    toggled: &'a HashSet<String>,
    /// Trimmed, lowercased; empty = not filtering.
    needle: String,
    rows: Vec<TreeRow>,
}

/// What of one database matches the query (objects already narrowed by `filter_explorer_tree`).
#[derive(Default)]
struct DbMatch {
    groups: Vec<SchemaGroup>,
    routines: Vec<RoutineInfo>,
    saved: bool,
    linked: bool,
    folders: bool,
}

impl DbMatch {
    fn any(&self) -> bool {
        !self.groups.is_empty()
            || !self.routines.is_empty()
            || self.saved
            || self.linked
            || self.folders
    }
}

/// One database's inputs for `schemas`; `groups`/`routines` are what to show, `all_*` give the totals.
struct DbCtx<'a> {
    conn: &'a ConnectionConfig,
    db: &'a str,
    key: &'a WorktreeKey,
    db_id: &'a str,
    groups: &'a [SchemaGroup],
    routines: &'a [RoutineInfo],
    all_groups: &'a [SchemaGroup],
    all_routines: &'a [RoutineInfo],
    filtering: bool,
}

impl Builder<'_, '_> {
    fn push(
        &mut self,
        id: String,
        depth: usize,
        kind: RowKind,
        open: Option<bool>,
        focusable: bool,
    ) {
        self.rows.push(TreeRow {
            id,
            depth,
            kind,
            open,
            focusable,
        });
    }

    fn note(&mut self, parent: &str, depth: usize, kind: RowKind) {
        self.push(format!("{parent}|note"), depth, kind, None, false);
    }

    fn filtering(&self) -> bool {
        !self.needle.is_empty()
    }

    fn contains(&self, s: &str) -> bool {
        s.to_lowercase().contains(&self.needle)
    }

    fn section(&mut self, s: &SectionInput<'_>) {
        let filtering = self.filtering();
        let plans: Vec<_> = s.conns.iter().map(|c| (*c, self.plan(c))).collect();
        if filtering && plans.iter().all(|(_, p)| p.is_none()) {
            return;
        }
        if s.show_header {
            let open = filtering || !s.collapsed;
            self.push(
                format!("sec:{}", s.key),
                0,
                RowKind::Section {
                    key: s.key.clone(),
                    title: s.title.clone(),
                },
                Some(open),
                true,
            );
            if !open {
                return;
            }
        }
        let depth = usize::from(s.show_header);
        for (conn, plan) in plans {
            match (filtering, plan) {
                (false, _) => self.connection(&s.key, conn, depth),
                (true, Some(plan)) => self.filtered_connection(&s.key, conn, plan, depth),
                (true, None) => {}
            }
        }
    }

    /// `None` = connection not kept by the query.
    fn plan(&self, conn: &ConnectionConfig) -> Option<Vec<(String, DbMatch)>> {
        if !self.filtering() {
            return None;
        }
        let mut dbs = Vec::new();
        if let Some(Loadable::Ready(names)) = self.input.databases.get(&conn.id) {
            for db in names {
                let m = self.db_match(conn, db);
                if m.any() || self.contains(db) {
                    dbs.push((db.clone(), m));
                }
            }
        }
        (!dbs.is_empty() || self.contains(&conn.name)).then_some(dbs)
    }

    fn db_match(&self, conn: &ConnectionConfig, db: &str) -> DbMatch {
        let key = WorktreeKey::new(conn.id.clone(), db);
        let Some(Loadable::Ready(groups)) = self.input.objects.get(&key) else {
            return DbMatch::default();
        };
        let routines: &[RoutineInfo] = match self.input.routines.get(&key) {
            Some(Loadable::Ready(r)) => r,
            _ => &[],
        };
        let x = self.input.extras.get(&key);
        let saved = x.map(|x| x.saved.as_slice()).unwrap_or_default();
        let f = filter_explorer_tree(&self.needle, saved, groups, routines, &[]);
        let linked = x.is_some_and(|x| x.linked_files.iter().any(|p| self.contains(p)));
        let folders = x.is_some_and(|x| {
            x.folders
                .iter()
                .any(|(name, objs)| self.contains(name) || objs.iter().any(|o| self.contains(o)))
        });
        DbMatch {
            groups: f.schemas,
            routines: f.routines,
            saved: !f.saved_query_ids.is_empty(),
            linked,
            folders,
        }
    }

    fn filtered_connection(
        &mut self,
        section: &str,
        conn: &ConnectionConfig,
        dbs: Vec<(String, DbMatch)>,
        depth: usize,
    ) {
        let id = format!("{section}|{}", conn.id);
        let open = if dbs.is_empty() {
            self.open_flag(&id)
        } else {
            true
        };
        let kind = RowKind::Connection {
            section: section.into(),
            conn_id: conn.id.clone(),
        };
        self.push(id.clone(), depth, kind, Some(open), true);
        for (db, m) in dbs {
            self.filtered_database(section, conn, &db, m, &id, depth + 1);
        }
    }

    fn filtered_database(
        &mut self,
        section: &str,
        conn: &ConnectionConfig,
        db: &str,
        m: DbMatch,
        conn_row: &str,
        depth: usize,
    ) {
        let id = format!("{conn_row}|{db}");
        let key = WorktreeKey::new(conn.id.clone(), db);
        let open = if m.any() { true } else { self.open_flag(&id) };
        self.push(
            id.clone(),
            depth,
            RowKind::Database {
                section: section.into(),
                key: key.clone(),
            },
            Some(open),
            true,
        );
        if !m.any() {
            return;
        }
        let d = depth + 1;
        let sec = || section.to_string();
        if m.saved {
            self.push(
                format!("{id}|saved"),
                d,
                RowKind::SavedQueries {
                    section: sec(),
                    key: key.clone(),
                },
                None,
                false,
            );
        }
        if m.linked {
            self.push(
                format!("{id}|linked"),
                d,
                RowKind::LinkedSql {
                    section: sec(),
                    key: key.clone(),
                },
                None,
                false,
            );
        }
        if m.folders {
            self.push(
                format!("{id}|folders"),
                d,
                RowKind::TableFolders {
                    section: sec(),
                    key: key.clone(),
                },
                None,
                false,
            );
        }
        // Both are Ready here: `m.any()` is only true after a Ready objects lookup.
        let all_groups: &[SchemaGroup] = match self.input.objects.get(&key) {
            Some(Loadable::Ready(g)) => g,
            _ => &[],
        };
        let all_routines: &[RoutineInfo] = match self.input.routines.get(&key) {
            Some(Loadable::Ready(r)) => r,
            _ => &[],
        };
        let cx = DbCtx {
            conn,
            db,
            key: &key,
            db_id: &id,
            groups: &m.groups,
            routines: &m.routines,
            all_groups,
            all_routines,
            filtering: true,
        };
        self.schemas(&cx, d);
    }

    fn connection(&mut self, section: &str, conn: &ConnectionConfig, depth: usize) {
        let id = format!("{section}|{}", conn.id);
        let open = self.open_flag(&id);
        let kind = RowKind::Connection {
            section: section.into(),
            conn_id: conn.id.clone(),
        };
        let dbs = self.input.databases.get(&conn.id);
        self.push(id.clone(), depth, kind, Some(open), true);
        if !open {
            return;
        }
        match dbs {
            None => {}
            Some(Loadable::Loading) => self.note(
                &id,
                depth + 1,
                RowKind::Connecting {
                    conn_id: conn.id.clone(),
                },
            ),
            Some(Loadable::Failed(_)) => self.note(
                &id,
                depth + 1,
                RowKind::ConnError {
                    conn_id: conn.id.clone(),
                },
            ),
            Some(Loadable::Ready(dbs)) => {
                for db in dbs {
                    self.database(section, conn, db, &id, depth + 1);
                }
            }
        }
    }

    fn open_flag(&self, id: &str) -> bool {
        is_open(id, self.toggled)
    }

    fn database(
        &mut self,
        section: &str,
        conn: &ConnectionConfig,
        db: &str,
        conn_row: &str,
        depth: usize,
    ) {
        let id = format!("{conn_row}|{db}");
        let key = WorktreeKey::new(conn.id.clone(), db);
        let open = self.open_flag(&id);
        self.push(
            id.clone(),
            depth,
            RowKind::Database {
                section: section.into(),
                key: key.clone(),
            },
            Some(open),
            true,
        );
        if !open {
            return;
        }
        let d = depth + 1;
        if let Some(x) = self.input.extras.get(&key) {
            if !x.saved.is_empty() {
                let sid = format!("{id}|saved");
                let o = self.open_flag(&sid);
                self.push(
                    sid,
                    d,
                    RowKind::SavedQueries {
                        section: section.into(),
                        key: key.clone(),
                    },
                    Some(o),
                    false,
                );
            }
            if !x.linked_files.is_empty() {
                self.push(
                    format!("{id}|linked"),
                    d,
                    RowKind::LinkedSql {
                        section: section.into(),
                        key: key.clone(),
                    },
                    None,
                    false,
                );
            }
            if !x.folders.is_empty() {
                self.push(
                    format!("{id}|folders"),
                    d,
                    RowKind::TableFolders {
                        section: section.into(),
                        key: key.clone(),
                    },
                    None,
                    false,
                );
            }
        }
        let routines: &[RoutineInfo] = match self.input.routines.get(&key) {
            Some(Loadable::Ready(r)) => r,
            _ => &[],
        };
        let routines_failed = matches!(self.input.objects.get(&key), Some(Loadable::Ready(_)))
            && matches!(self.input.routines.get(&key), Some(Loadable::Failed(_)));
        let routines_error = routines_failed.then(|| RowKind::RoutinesError { key: key.clone() });
        match self.input.objects.get(&key) {
            None | Some(Loadable::Loading) => self.note(&id, d, RowKind::LoadingObjects { key }),
            Some(Loadable::Failed(_)) => self.note(&id, d, RowKind::ObjectsError { key }),
            Some(Loadable::Ready(groups)) if groups.is_empty() && routines.is_empty() => {
                self.note(&id, d, RowKind::NoObjects { key })
            }
            Some(Loadable::Ready(groups)) => {
                let cx = DbCtx {
                    conn,
                    db,
                    key: &key,
                    db_id: &id,
                    groups,
                    routines,
                    all_groups: groups,
                    all_routines: routines,
                    filtering: false,
                };
                self.schemas(&cx, d)
            }
        }
        if let Some(kind) = routines_error {
            self.push(format!("{id}|routines-error"), d, kind, None, false);
        }
    }

    fn schemas(&mut self, cx: &DbCtx<'_>, depth: usize) {
        let DbCtx {
            conn, key, db_id, ..
        } = cx;
        let show_level = shows_schema_level(cx.db, cx.all_groups);
        let by_schema = group_routines(cx.routines);
        let all_by_schema = group_routines(cx.all_routines);
        for schema in tree_schemas(cx.groups, cx.routines) {
            let (sid, kd) = match (&schema, show_level) {
                (Some(name), true) => {
                    let sid = format!("{db_id}|s:{name}");
                    let open = cx.filtering || self.open_flag(&sid);
                    self.push(
                        sid.clone(),
                        depth,
                        RowKind::Schema {
                            key: (*key).clone(),
                            schema: name.clone(),
                        },
                        Some(open),
                        true,
                    );
                    if !open {
                        continue;
                    }
                    (sid, depth + 1)
                }
                _ => (db_id.to_string(), depth),
            };
            let sname = schema.clone().unwrap_or_default();
            let kinds = cx
                .groups
                .iter()
                .filter(|g| g.schema == schema)
                .flat_map(|g| &g.kinds);
            for k in kinds {
                let kid = format!("{sid}|k:{sname}:{}", k.kind);
                let open = cx.filtering || self.open_flag(&kid);
                let total = cx
                    .all_groups
                    .iter()
                    .filter(|g| g.schema == schema)
                    .flat_map(|g| &g.kinds)
                    .filter(|a| a.kind == k.kind)
                    .map(|a| a.objects.len())
                    .sum();
                self.push(
                    kid,
                    kd,
                    RowKind::Kind {
                        key: (*key).clone(),
                        schema: schema.clone(),
                        kind: k.kind.clone(),
                        shown: k.objects.len(),
                        total,
                    },
                    Some(open),
                    true,
                );
                if !open {
                    continue;
                }
                for name in &k.objects {
                    let object = object_ref(conn.engine, schema.as_deref(), name);
                    self.push(
                        format!("{sid}|o:{object}"),
                        kd + 1,
                        RowKind::Object {
                            key: (*key).clone(),
                            schema: schema.clone(),
                            name: name.clone(),
                            object,
                            kind: k.kind.clone(),
                        },
                        None,
                        true,
                    );
                }
            }
            for g in by_schema.get(&schema).into_iter().flatten() {
                let rid = format!("{sid}|r:{sname}:{}", g.kind.as_str());
                let open = cx.filtering || self.open_flag(&rid);
                let total = all_by_schema
                    .get(&schema)
                    .into_iter()
                    .flatten()
                    .filter(|a| a.kind == g.kind)
                    .map(|a| a.items.len())
                    .sum();
                self.push(
                    rid,
                    kd,
                    RowKind::RoutineKind {
                        key: (*key).clone(),
                        schema: schema.clone(),
                        kind: g.kind,
                        shown: g.items.len(),
                        total,
                    },
                    Some(open),
                    true,
                );
                if !open {
                    continue;
                }
                for r in &g.items {
                    // Triggers on different tables can share a name.
                    let name = match &r.table {
                        Some(t) => format!("{t}.{}", r.display_name()),
                        None => r.display_name(),
                    };
                    self.push(
                        format!("{sid}|f:{}:{name}", g.kind.as_str()),
                        kd + 1,
                        RowKind::Routine {
                            key: (*key).clone(),
                            routine: r.clone(),
                        },
                        None,
                        true,
                    );
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavKey {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavOutcome {
    Focus(String),
    Toggle(String),
    ToFilter,
    Stay,
}

pub fn navigate(rows: &[TreeRow], cursor: Option<&str>, key: NavKey) -> NavOutcome {
    fn focus(row: &TreeRow) -> NavOutcome {
        NavOutcome::Focus(row.id.clone())
    }
    let Some(i) = cursor.and_then(|id| rows.iter().position(|r| r.id == id)) else {
        return match key {
            NavKey::Down => rows
                .iter()
                .find(|r| r.focusable)
                .map_or(NavOutcome::Stay, focus),
            _ => NavOutcome::Stay,
        };
    };
    let row = &rows[i];
    match key {
        NavKey::Down => rows[i + 1..]
            .iter()
            .find(|r| r.focusable)
            .map_or(NavOutcome::Stay, focus),
        NavKey::Up => rows[..i]
            .iter()
            .rev()
            .find(|r| r.focusable)
            .map_or(NavOutcome::ToFilter, focus),
        NavKey::Right => match row.open {
            Some(false) => NavOutcome::Toggle(row.id.clone()),
            Some(true) => match rows[i + 1..].iter().find(|r| r.focusable) {
                Some(next) if next.depth > row.depth => focus(next),
                _ => NavOutcome::Stay,
            },
            None => NavOutcome::Stay,
        },
        NavKey::Left => match row.open {
            Some(true) => NavOutcome::Toggle(row.id.clone()),
            _ => rows[..i]
                .iter()
                .rev()
                .find(|r| r.focusable && r.depth < row.depth)
                .map_or(NavOutcome::Stay, focus),
        },
    }
}

/// Byte range of the first case-insensitive occurrence of `query` (trimmed) in `label`; `None`
/// for a blank query or no match.
pub fn match_range(label: &str, query: &str) -> Option<Range<usize>> {
    let needle: Vec<char> = query.trim().chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return None;
    }
    label.char_indices().find_map(|(start, _)| {
        let mut rest = needle.as_slice();
        for (i, c) in label[start..].char_indices() {
            for l in c.to_lowercase() {
                rest = rest.strip_prefix(&[l])?;
            }
            if rest.is_empty() {
                return Some(start..start + i + c.len_utf8());
            }
        }
        None
    })
}

/// Ids of the rows that carry the selection fill: each row `on_path` (selected connection,
/// active database, active object) with no row below it on the path, so only the deepest
/// visible step is filled and collapsing an ancestor moves the fill up to it.
pub fn selection_fill(rows: &[TreeRow], on_path: impl Fn(&RowKind) -> bool) -> HashSet<String> {
    let path: Vec<&str> = rows
        .iter()
        .filter(|r| on_path(&r.kind))
        .map(|r| r.id.as_str())
        .collect();
    path.iter()
        .filter(|id| {
            let below = format!("{id}|");
            !path.iter().any(|other| other.starts_with(&below))
        })
        .map(|id| id.to_string())
        .collect()
}

/// The rows of `old` replaced in `new` (compared by id) and how many replace them; `None` when
/// the id sequence is unchanged.
pub fn changed_span(old: &[TreeRow], new: &[TreeRow]) -> Option<(Range<usize>, usize)> {
    let head = old
        .iter()
        .zip(new)
        .take_while(|(a, b)| a.id == b.id)
        .count();
    if head == old.len() && head == new.len() {
        return None;
    }
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a.id == b.id)
        .count();
    Some((head..old.len() - tail, new.len() - head - tail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection_org::{FAVORITES_SECTION_KEY, UNGROUPED_SECTION_KEY, group_section_key, tag_section_key};
    use crate::explorer::KindGroup;
    use manta_core::connection::{EngineKind, EnvTag};

    #[test]
    fn selection_fill_sits_on_the_deepest_visible_path_row() {
        let row = |id: &str, on: bool| TreeRow {
            id: id.into(),
            depth: 0,
            kind: if on { RowKind::Footnote } else { RowKind::Section { key: String::new(), title: String::new() } },
            open: None,
            focusable: true,
        };
        let on = |k: &RowKind| matches!(k, RowKind::Footnote);
        let fill = |rows: &[TreeRow]| {
            let mut ids: Vec<String> = selection_fill(rows, on).into_iter().collect();
            ids.sort();
            ids
        };
        let conn = row("s|c1", true);
        let db = row("s|c1|shop", true);
        let table = row("s|c1|shop|o:t", true);
        let other = row("s|c1|shop|o:u", false);
        // Everything open: only the table.
        assert_eq!(fill(&[conn.clone(), db.clone(), table.clone(), other]), ["s|c1|shop|o:t"]);
        // Table's heading collapsed: the database.
        assert_eq!(fill(&[conn.clone(), db.clone()]), ["s|c1|shop"]);
        // Connection collapsed: the connection.
        assert_eq!(fill(std::slice::from_ref(&conn)), ["s|c1"]);
        // `s|c1x` is not under `s|c1`; the same connection in another section fills there too.
        assert_eq!(
            fill(&[conn.clone(), row("s|c1x", true), row("fav|c1", true), db]),
            ["fav|c1", "s|c1x", "s|c1|shop"]
        );
    }

    #[test]
    fn non_tree_ids_default_open() {
        assert!(default_open("schema:c1~shop:public"));
        assert!(default_open("kind:x:y:table"));
        assert!(!default_open("__ungrouped__|c1"));
        assert!(!default_open("__ungrouped__|c1|shop"));
    }

    fn conn(id: &str, engine: EngineKind) -> ConnectionConfig {
        let mut c = ConnectionConfig::new(id, engine, EnvTag::Local);
        c.id = id.into();
        c
    }

    fn ungrouped(c: &ConnectionConfig) -> SectionInput<'_> {
        SectionInput {
            key: UNGROUPED_SECTION_KEY.into(),
            title: "Ungrouped".into(),
            show_header: false,
            collapsed: false,
            conns: vec![c],
        }
    }

    fn uid(rest: &str) -> String {
        format!("{UNGROUPED_SECTION_KEY}|{rest}")
    }

    fn set(ids: &[String]) -> HashSet<String> {
        ids.iter().cloned().collect()
    }

    type Maps = (
        HashMap<String, Loadable<Vec<String>>>,
        HashMap<WorktreeKey, Loadable<Vec<SchemaGroup>>>,
        HashMap<WorktreeKey, Loadable<Vec<RoutineInfo>>>,
        HashMap<WorktreeKey, DbExtras>,
    );

    fn maps() -> Maps {
        Default::default()
    }

    fn input<'a>(sections: Vec<SectionInput<'a>>, m: &'a Maps) -> TreeInput<'a> {
        TreeInput {
            sections,
            databases: &m.0,
            objects: &m.1,
            routines: &m.2,
            extras: &m.3,
        }
    }

    fn kind(kind: &str, objs: &[&str]) -> KindGroup {
        KindGroup {
            kind: kind.into(),
            objects: objs.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn seq(name: &str, schema: Option<&str>) -> RoutineInfo {
        RoutineInfo {
            kind: RoutineKind::Sequence,
            schema: schema.map(str::to_string),
            name: name.into(),
            signature: None,
            table: None,
        }
    }

    fn ids(rows: &[TreeRow]) -> Vec<String> {
        rows.iter().map(|r| r.id.clone()).collect()
    }

    #[test]
    fn closed_connection_shows_only_its_row() {
        let c = conn("c1", EngineKind::Postgres);
        let m = maps();
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), "").rows;
        assert_eq!(ids(&rows), [uid("c1")]);
        assert_eq!(rows[0].open, Some(false));
    }

    fn mysql_shop() -> Maps {
        let key = WorktreeKey::new("c1", "shop");
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Ready(vec!["shop".into()]));
        m.1.insert(
            key.clone(),
            Loadable::Ready(vec![SchemaGroup {
                schema: None,
                kinds: vec![kind("table", &["orders", "users"])],
            }]),
        );
        m.2.insert(key, Loadable::Ready(vec![seq("orders_id_seq", None)]));
        m
    }

    #[test]
    fn open_database_lists_schema_kinds_and_objects_with_sequences_closed() {
        let c = conn("c1", EngineKind::MySql);
        let m = mysql_shop();
        let toggled = set(&[uid("c1"), uid("c1|shop")]);
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &toggled, "").rows;
        assert_eq!(
            ids(&rows),
            [
                uid("c1"),
                uid("c1|shop"),
                uid("c1|shop|k::table"),
                uid("c1|shop|o:orders"),
                uid("c1|shop|o:users"),
                uid("c1|shop|r::sequence"),
            ]
        );
    }

    #[test]
    fn objects_sit_one_level_below_their_heading() {
        let c = conn("c1", EngineKind::MySql);
        let m = mysql_shop();
        let toggled = set(&[uid("c1"), uid("c1|shop")]);
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &toggled, "").rows;
        let heading = rows.iter().find(|r| r.id.ends_with("|k::table")).unwrap();
        let obj = rows.iter().find(|r| r.id.ends_with("|o:orders")).unwrap();
        assert_eq!(obj.depth, heading.depth + 1);
    }

    #[test]
    fn same_connection_expands_per_section() {
        let c = conn("c1", EngineKind::Postgres);
        let g = group_section_key("g");
        let section = |key: &str| SectionInput {
            key: key.into(),
            title: key.into(),
            show_header: true,
            collapsed: false,
            conns: vec![&c],
        };
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Ready(vec!["db".into()]));
        let fav = format!("{FAVORITES_SECTION_KEY}|c1");
        let grp = format!("{g}|c1");
        let rows = build_rows(
            &input(vec![section(FAVORITES_SECTION_KEY), section(&g)], &m),
            &set(std::slice::from_ref(&fav)),
            "",
        )
        .rows;
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap().open;
        assert_eq!(row(&fav), Some(true));
        assert_eq!(row(&grp), Some(false));
        assert!(rows.iter().all(|r| !r.id.starts_with(&format!("{grp}|"))));
    }

    #[test]
    fn group_name_with_a_pipe_keeps_connection_and_database_closed_by_default() {
        let c = conn("c1", EngineKind::Postgres);
        let g = group_section_key("Prod | EU");
        let s = SectionInput {
            key: g.clone(),
            title: "Prod | EU".into(),
            show_header: true,
            collapsed: false,
            conns: vec![&c],
        };
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Ready(vec!["db".into()]));
        let conn_row = format!("{g}|c1");
        assert!(!default_open(&conn_row));
        let rows = build_rows(&input(vec![s], &m), &set(std::slice::from_ref(&conn_row)), "").rows;
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap().open;
        assert_eq!(row(&conn_row), Some(true));
        assert_eq!(row(&format!("{conn_row}|db")), Some(false));
    }

    #[test]
    fn tag_name_with_a_pipe_keeps_connection_and_database_closed_by_default() {
        let c = conn("c1", EngineKind::Postgres);
        let g = tag_section_key("Prod | EU");
        let s = SectionInput {
            key: g.clone(),
            title: "Prod | EU".into(),
            show_header: true,
            collapsed: false,
            conns: vec![&c],
        };
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Ready(vec!["db".into()]));
        let conn_row = format!("{g}|c1");
        assert!(!default_open(&conn_row));
        let rows = build_rows(&input(vec![s], &m), &set(std::slice::from_ref(&conn_row)), "").rows;
        let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap().open;
        assert_eq!(row(&conn_row), Some(true));
        assert_eq!(row(&format!("{conn_row}|db")), Some(false));
    }

    #[test]
    fn collapsed_section_hides_its_connections() {
        let c = conn("c1", EngineKind::Postgres);
        let mut s = ungrouped(&c);
        s.show_header = true;
        s.collapsed = true;
        let m = maps();
        let rows = build_rows(&input(vec![s], &m), &HashSet::new(), "").rows;
        assert_eq!(ids(&rows), [format!("sec:{UNGROUPED_SECTION_KEY}")]);
        assert_eq!(rows[0].open, Some(false));
    }

    #[test]
    fn connection_depth_follows_section_header() {
        let c = conn("c1", EngineKind::Postgres);
        let m = maps();
        let mut s = ungrouped(&c);
        assert_eq!(
            build_rows(&input(vec![s], &m), &HashSet::new(), "").rows[0].depth,
            0
        );
        s = ungrouped(&c);
        s.show_header = true;
        assert_eq!(
            build_rows(&input(vec![s], &m), &HashSet::new(), "").rows[1].depth,
            1
        );
    }

    #[test]
    fn loading_and_failed_states_become_note_rows() {
        let c = conn("c1", EngineKind::MySql);
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Loading);
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &set(&[uid("c1")]), "").rows;
        assert_eq!(
            rows[1].kind,
            RowKind::Connecting {
                conn_id: "c1".into()
            }
        );
        assert!(!rows[1].focusable);

        let key = WorktreeKey::new("c1", "shop");
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Ready(vec!["shop".into()]));
        m.1.insert(
            key.clone(),
            Loadable::Failed(crate::explorer::LoadError::Other("x".into())),
        );
        let rows = build_rows(
            &input(vec![ungrouped(&c)], &m),
            &set(&[uid("c1"), uid("c1|shop")]),
            "",
        )
        .rows;
        assert_eq!(rows[2].kind, RowKind::ObjectsError { key });
        assert!(!rows[2].focusable);
    }

    #[test]
    fn failed_routines_add_a_note_after_the_object_rows() {
        let c = conn("c1", EngineKind::MySql);
        let key = WorktreeKey::new("c1", "shop");
        let mut m = mysql_shop();
        m.2.insert(
            key.clone(),
            Loadable::Failed(crate::explorer::LoadError::Other("x".into())),
        );
        let rows = build_rows(
            &input(vec![ungrouped(&c)], &m),
            &set(&[uid("c1"), uid("c1|shop")]),
            "",
        )
        .rows;
        let last = rows.last().unwrap();
        assert_eq!(last.id, uid("c1|shop|routines-error"));
        assert_eq!(last.kind, RowKind::RoutinesError { key });
        assert_eq!((last.open, last.focusable), (None, false));
        assert!(matches!(rows[rows.len() - 2].kind, RowKind::Object { .. }));
    }

    #[test]
    fn saved_linked_and_folders_rows_appear_only_with_content() {
        let c = conn("c1", EngineKind::MySql);
        let key = WorktreeKey::new("c1", "shop");
        let toggled = set(&[uid("c1"), uid("c1|shop")]);
        let mut m = mysql_shop();
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &toggled, "").rows;
        assert!(!rows.iter().any(|r| matches!(
            r.kind,
            RowKind::SavedQueries { .. } | RowKind::LinkedSql { .. } | RowKind::TableFolders { .. }
        )));

        m.3.insert(
            key,
            DbExtras {
                saved: vec![("q1".into(), "Q".into())],
                linked_files: vec!["a.sql".into()],
                folders: vec![("f".into(), vec!["orders".into()])],
            },
        );
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &toggled, "").rows;
        assert_eq!(
            ids(&rows)[2..5],
            [
                uid("c1|shop|saved"),
                uid("c1|shop|linked"),
                uid("c1|shop|folders")
            ]
        );
        assert!(rows[2..5].iter().all(|r| !r.focusable));
        assert!(matches!(rows[5].kind, RowKind::Kind { .. }));
    }

    #[test]
    fn postgres_with_two_schemas_nests_kinds_under_schema_rows() {
        let c = conn("c1", EngineKind::Postgres);
        let key = WorktreeKey::new("c1", "app");
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Ready(vec!["app".into()]));
        m.1.insert(
            key.clone(),
            Loadable::Ready(vec![
                SchemaGroup {
                    schema: Some("public".into()),
                    kinds: vec![kind("table", &["a"])],
                },
                SchemaGroup {
                    schema: Some("reporting".into()),
                    kinds: vec![kind("view", &["v"])],
                },
            ]),
        );
        m.2.insert(key, Loadable::Ready(vec![seq("s", Some("public"))]));
        let rows = build_rows(
            &input(vec![ungrouped(&c)], &m),
            &set(&[uid("c1"), uid("c1|app")]),
            "",
        )
        .rows;
        assert_eq!(
            ids(&rows)[2..],
            [
                uid("c1|app|s:public"),
                uid("c1|app|s:public|k:public:table"),
                uid("c1|app|s:public|o:public.a"),
                uid("c1|app|s:public|r:public:sequence"),
                uid("c1|app|s:reporting"),
                uid("c1|app|s:reporting|k:reporting:view"),
                uid("c1|app|s:reporting|o:reporting.v"),
            ]
        );
        assert_eq!((rows[2].depth, rows[3].depth, rows[4].depth), (2, 3, 4));
    }

    #[test]
    fn mssql_with_dbo_and_sales_nests_qualified_objects_under_schema_rows() {
        let c = conn("c1", EngineKind::MsSql);
        let key = WorktreeKey::new("c1", "app_db");
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Ready(vec!["app_db".into()]));
        m.1.insert(
            key,
            Loadable::Ready(vec![
                SchemaGroup {
                    schema: Some("dbo".into()),
                    kinds: vec![kind("table", &["orders"])],
                },
                SchemaGroup {
                    schema: Some("sales".into()),
                    kinds: vec![kind("view", &["v_orders"])],
                },
            ]),
        );
        let rows = build_rows(
            &input(vec![ungrouped(&c)], &m),
            &set(&[uid("c1"), uid("c1|app_db")]),
            "",
        )
        .rows;
        assert_eq!(
            ids(&rows)[2..],
            [
                uid("c1|app_db|s:dbo"),
                uid("c1|app_db|s:dbo|k:dbo:table"),
                uid("c1|app_db|s:dbo|o:dbo.orders"),
                uid("c1|app_db|s:sales"),
                uid("c1|app_db|s:sales|k:sales:view"),
                uid("c1|app_db|s:sales|o:sales.v_orders"),
            ]
        );
    }

    #[test]
    fn toggling_a_default_open_node_closes_it() {
        assert!(is_open("a|b|c|k::table", &HashSet::new()));
        assert!(!is_open(
            "a|b|c|k::table",
            &HashSet::from(["a|b|c|k::table".to_string()])
        ));
        assert!(!is_open("a|b|c|r::sequence", &HashSet::new()));
        assert!(!is_open("a|b|c|saved", &HashSet::new()));
        assert!(!is_open("a|b", &HashSet::new()));
        assert!(!is_open("a|b|saved", &HashSet::new()));
    }

    fn ready(m: &mut Maps, c: &str, db: &str, kinds: Vec<KindGroup>) {
        let key = WorktreeKey::new(c, db);
        m.0.insert(c.into(), Loadable::Ready(vec![db.into()]));
        m.1.insert(
            key,
            Loadable::Ready(vec![SchemaGroup {
                schema: None,
                kinds,
            }]),
        );
    }

    fn object_names(rows: &[TreeRow]) -> Vec<&str> {
        rows.iter()
            .filter_map(|r| match &r.kind {
                RowKind::Object { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn filter_reaches_objects_in_any_loaded_database() {
        let c1 = conn("c1", EngineKind::Postgres);
        let c2 = conn("c2", EngineKind::MySql);
        let mut m = maps();
        ready(
            &mut m,
            "c1",
            "shop",
            vec![kind("table", &["orders", "users"])],
        );
        ready(&mut m, "c2", "crm", vec![kind("table", &["orders_old"])]);
        let t = build_rows(
            &input(vec![ungrouped(&c1), ungrouped(&c2)], &m),
            &HashSet::new(),
            "ORD",
        );
        assert_eq!(object_names(&t.rows), ["orders", "orders_old"]);
        assert!(
            t.rows
                .iter()
                .filter(|r| matches!(
                    r.kind,
                    RowKind::Connection { .. } | RowKind::Database { .. }
                ))
                .all(|r| r.open == Some(true))
        );
        assert_eq!(t.rows.last().unwrap().kind, RowKind::Footnote);
        assert!(!t.rows.last().unwrap().focusable);
        assert!(
            matches!(t.rows[t.enter_target.unwrap()].kind, RowKind::Object { ref name, .. } if name == "orders")
        );
    }

    #[test]
    fn loading_database_matches_by_name_only() {
        let c = conn("c1", EngineKind::MySql);
        let mut m = maps();
        m.0.insert(
            "c1".into(),
            Loadable::Ready(vec!["orders_db".into(), "shop".into()]),
        );
        m.1.insert(WorktreeKey::new("c1", "orders_db"), Loadable::Loading);
        m.1.insert(WorktreeKey::new("c1", "shop"), Loadable::Loading);
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), "orders").rows;
        assert_eq!(
            ids(&rows),
            [uid("c1"), uid("c1|orders_db"), "footnote".to_string()]
        );
        assert_eq!(rows[0].open, Some(true));
        assert_eq!(rows[1].open, Some(false));
    }

    #[test]
    fn failed_connection_shows_only_when_its_name_matches() {
        let c = conn("c1", EngineKind::MySql);
        let mut m = maps();
        m.0.insert(
            "c1".into(),
            Loadable::Failed(crate::explorer::LoadError::Other("x".into())),
        );
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), "c1").rows;
        assert_eq!(ids(&rows), [uid("c1"), "footnote".to_string()]);
        assert_eq!(rows[0].open, Some(false));
        let t = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), "zzz");
        assert!(t.rows.is_empty() && t.enter_target.is_none());
    }

    #[test]
    fn connection_name_match_without_descendants_stays_closed() {
        let c = conn("demo", EngineKind::Postgres);
        let mut m = maps();
        ready(&mut m, "demo", "shop", vec![kind("table", &["a"])]);
        let t = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), "demo");
        assert_eq!(ids(&t.rows), [uid("demo"), "footnote".to_string()]);
        assert_eq!(t.rows[0].open, Some(false));
        assert_eq!(t.enter_target, Some(0));
    }

    #[test]
    fn heading_counts_show_shown_over_total() {
        let c = conn("c1", EngineKind::MySql);
        let mut m = maps();
        ready(
            &mut m,
            "c1",
            "shop",
            vec![kind("table", &["a", "b", "needle", "d"])],
        );
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), "needle").rows;
        let h = rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::Kind { .. }))
            .unwrap();
        assert!(matches!(
            h.kind,
            RowKind::Kind {
                shown: 1,
                total: 4,
                ..
            }
        ));
        assert_eq!(h.open, Some(true));
    }

    #[test]
    fn enter_target_prefers_object_then_database_then_connection() {
        let c = conn("c1", EngineKind::MySql);
        let mut m = maps();
        ready(&mut m, "c1", "shop", vec![kind("table", &["orders"])]);
        let t = |q: &str| {
            let t = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), q);
            t.enter_target.map(|i| t.rows[i].kind.clone())
        };
        assert!(matches!(t("orders"), Some(RowKind::Object { .. })));
        assert!(matches!(t("shop"), Some(RowKind::Database { .. })));
        assert!(matches!(t("c1"), Some(RowKind::Connection { .. })));
        assert_eq!(t("nothing"), None);
    }

    #[test]
    fn empty_query_has_no_footnote_and_no_enter_target() {
        let c = conn("c1", EngineKind::MySql);
        let m = mysql_shop();
        for q in ["", "   "] {
            let t = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), q);
            assert!(t.enter_target.is_none());
            assert!(!t.rows.iter().any(|r| r.kind == RowKind::Footnote));
        }
    }

    #[test]
    fn routine_ids_differ_across_kinds() {
        let c = conn("c1", EngineKind::MySql);
        let key = WorktreeKey::new("c1", "shop");
        let mut m = mysql_shop();
        let f = |kind| RoutineInfo {
            kind,
            schema: None,
            name: "x".into(),
            signature: None,
            table: None,
        };
        m.2.insert(
            key,
            Loadable::Ready(vec![f(RoutineKind::Function), f(RoutineKind::Procedure)]),
        );
        let toggled = set(&[uid("c1"), uid("c1|shop")]);
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &toggled, "").rows;
        let routine_ids: Vec<_> = rows
            .iter()
            .filter(|r| matches!(r.kind, RowKind::Routine { .. }))
            .map(|r| &r.id)
            .collect();
        assert_eq!(routine_ids.len(), 2);
        assert_ne!(routine_ids[0], routine_ids[1]);
    }

    #[test]
    fn same_named_triggers_on_two_tables_get_distinct_ids_and_navigate() {
        let c = conn("c1", EngineKind::MySql);
        let key = WorktreeKey::new("c1", "shop");
        let mut m = mysql_shop();
        let r = |kind, name: &str, table: Option<&str>| RoutineInfo {
            kind,
            schema: None,
            name: name.into(),
            signature: None,
            table: table.map(str::to_string),
        };
        m.2.insert(
            key,
            Loadable::Ready(vec![
                r(RoutineKind::Trigger, "audit", Some("orders")),
                r(RoutineKind::Trigger, "audit", Some("users")),
                r(RoutineKind::Trigger, "zz", None),
            ]),
        );
        let toggled = set(&[uid("c1"), uid("c1|shop")]);
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &toggled, "").rows;
        let t: Vec<_> = rows
            .iter()
            .filter(|r| matches!(r.kind, RowKind::Routine { .. }))
            .map(|r| r.id.clone())
            .collect();
        assert_eq!(t.len(), 3);
        assert_ne!(t[0], t[1]);
        assert!(t[2].ends_with("|f:trigger:zz"));
        assert_eq!(navigate(&rows, Some(&t[0]), NavKey::Down), focus(&t[1]));
        assert_eq!(navigate(&rows, Some(&t[1]), NavKey::Down), focus(&t[2]));
    }

    fn extras_for(m: &mut Maps, c: &str, db: &str, x: DbExtras) {
        m.3.insert(WorktreeKey::new(c, db), x);
    }

    #[test]
    fn block_rows_match_saved_linked_and_folders_and_carry_no_children() {
        let c = conn("c1", EngineKind::MySql);
        let cases = [
            (
                "report",
                DbExtras {
                    saved: vec![("q".into(), "Report".into()), ("z".into(), "Other".into())],
                    ..Default::default()
                },
                "saved",
            ),
            (
                "migr",
                DbExtras {
                    linked_files: vec!["db/migrations/a.sql".into()],
                    ..Default::default()
                },
                "linked",
            ),
            (
                "fold",
                DbExtras {
                    folders: vec![("Folder".into(), vec!["x".into()])],
                    ..Default::default()
                },
                "folders",
            ),
            (
                "zzobj",
                DbExtras {
                    folders: vec![("Other".into(), vec!["zzobj".into()])],
                    ..Default::default()
                },
                "folders",
            ),
        ];
        for (q, x, tail) in cases {
            let mut m = maps();
            ready(&mut m, "c1", "shop", vec![kind("table", &["users"])]);
            extras_for(&mut m, "c1", "shop", x);
            let rows = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), q).rows;
            // Only the block row sits under the database: no schema/kind/object/note rows.
            assert_eq!(
                ids(&rows),
                [
                    uid("c1"),
                    uid("c1|shop"),
                    uid(&format!("c1|shop|{tail}")),
                    "footnote".to_string()
                ],
                "{q}"
            );
            let block = &rows[2];
            assert_eq!(
                (block.open, block.focusable, block.depth),
                (None, false, 2),
                "{q}"
            );
        }
        // Non-matching extras produce no block rows.
        let mut m = maps();
        ready(&mut m, "c1", "shop", vec![kind("table", &["users"])]);
        extras_for(
            &mut m,
            "c1",
            "shop",
            DbExtras {
                saved: vec![("q".into(), "Report".into())],
                ..Default::default()
            },
        );
        assert!(
            build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), "users")
                .rows
                .iter()
                .all(|r| {
                    !matches!(
                        r.kind,
                        RowKind::SavedQueries { .. }
                            | RowKind::LinkedSql { .. }
                            | RowKind::TableFolders { .. }
                    )
                })
        );
    }

    #[test]
    fn routine_filtering_counts_and_ids() {
        let c = conn("c1", EngineKind::MySql);
        let key = WorktreeKey::new("c1", "shop");
        let mut m = maps();
        ready(&mut m, "c1", "shop", vec![kind("table", &["users"])]);
        let f = |name: &str| RoutineInfo {
            kind: RoutineKind::Function,
            schema: None,
            name: name.into(),
            signature: None,
            table: None,
        };
        m.2.insert(
            key,
            Loadable::Ready(vec![f("calc_tax"), f("other"), f("more")]),
        );
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &HashSet::new(), "tax").rows;
        let h = rows
            .iter()
            .find(|r| matches!(r.kind, RowKind::RoutineKind { .. }))
            .unwrap();
        assert!(matches!(
            h.kind,
            RowKind::RoutineKind {
                shown: 1,
                total: 3,
                ..
            }
        ));
        assert_eq!(h.open, Some(true));
        let rs: Vec<_> = rows
            .iter()
            .filter(|r| matches!(r.kind, RowKind::Routine { .. }))
            .collect();
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].id, uid("c1|shop|f:function:calc_tax"));
        assert!(!rows.iter().any(|r| matches!(r.kind, RowKind::Kind { .. })));
    }

    #[test]
    fn schema_row_forced_open_while_filtering() {
        let c = conn("c1", EngineKind::Postgres);
        let key = WorktreeKey::new("c1", "app");
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Ready(vec!["app".into()]));
        m.1.insert(
            key,
            Loadable::Ready(vec![
                SchemaGroup {
                    schema: Some("public".into()),
                    kinds: vec![kind("table", &["a"])],
                },
                SchemaGroup {
                    schema: Some("reporting".into()),
                    kinds: vec![kind("view", &["v"])],
                },
            ]),
        );
        // Toggling the (default-closed) schema row must not matter while filtering.
        let rows = build_rows(
            &input(vec![ungrouped(&c)], &m),
            &set(&[uid("c1|app|s:reporting")]),
            "v",
        )
        .rows;
        let schemas: Vec<_> = rows
            .iter()
            .filter(|r| matches!(r.kind, RowKind::Schema { .. }))
            .collect();
        assert_eq!(schemas.len(), 1);
        assert_eq!(schemas[0].id, uid("c1|app|s:reporting"));
        assert_eq!(schemas[0].open, Some(true));
        assert_eq!(object_names(&rows), ["v"]);
    }

    #[test]
    fn filtering_drops_empty_sections_and_forces_headers_open() {
        let c1 = conn("c1", EngineKind::MySql);
        let c2 = conn("c2", EngineKind::MySql);
        let mut m = maps();
        ready(&mut m, "c1", "shop", vec![kind("table", &["needle"])]);
        ready(&mut m, "c2", "crm", vec![kind("table", &["hay"])]);
        fn sec<'a>(key: &str, c: &'a ConnectionConfig, collapsed: bool) -> SectionInput<'a> {
            SectionInput {
                key: key.into(),
                title: key.into(),
                show_header: true,
                collapsed,
                conns: vec![c],
            }
        }
        let rows = build_rows(
            &input(vec![sec("a", &c1, true), sec("b", &c2, false)], &m),
            &HashSet::new(),
            "needle",
        )
        .rows;
        let secs: Vec<_> = rows
            .iter()
            .filter(|r| matches!(r.kind, RowKind::Section { .. }))
            .collect();
        assert_eq!(secs.len(), 1);
        assert_eq!(
            (secs[0].id.as_str(), secs[0].open, secs[0].depth),
            ("sec:a", Some(true), 0)
        );
        assert_eq!(object_names(&rows), ["needle"]);
        assert_eq!(
            rows.iter()
                .find(|r| matches!(r.kind, RowKind::Connection { .. }))
                .unwrap()
                .depth,
            1
        );
    }

    #[test]
    fn same_connection_in_two_sections_is_kept_in_both_with_distinct_ids() {
        let c = conn("c1", EngineKind::MySql);
        let mut m = maps();
        ready(&mut m, "c1", "shop", vec![kind("table", &["orders"])]);
        let sec = |key: &str| SectionInput {
            key: key.into(),
            title: key.into(),
            show_header: true,
            collapsed: false,
            conns: vec![&c],
        };
        let rows = build_rows(
            &input(vec![sec("a"), sec("b")], &m),
            &HashSet::new(),
            "orders",
        )
        .rows;
        assert_eq!(object_names(&rows), ["orders", "orders"]);
        let o: Vec<_> = rows
            .iter()
            .filter(|r| matches!(r.kind, RowKind::Object { .. }))
            .map(|r| &r.id)
            .collect();
        assert_ne!(o[0], o[1]);
    }

    fn nav_row(id: &str, depth: usize, open: Option<bool>, focusable: bool) -> TreeRow {
        TreeRow {
            id: id.into(),
            depth,
            kind: RowKind::Footnote,
            open,
            focusable,
        }
    }

    fn focus(id: &str) -> NavOutcome {
        NavOutcome::Focus(id.into())
    }

    #[test]
    fn down_from_nothing_focuses_first_row() {
        let rows = [
            nav_row("note", 0, None, false),
            nav_row("a", 0, None, true),
            nav_row("b", 0, None, true),
        ];
        assert_eq!(navigate(&rows, None, NavKey::Down), focus("a"));
        assert_eq!(navigate(&rows, Some("gone"), NavKey::Down), focus("a"));
        assert_eq!(navigate(&rows, None, NavKey::Up), NavOutcome::Stay);
        assert_eq!(navigate(&rows, None, NavKey::Left), NavOutcome::Stay);
        assert_eq!(navigate(&rows, None, NavKey::Right), NavOutcome::Stay);
    }

    #[test]
    fn down_skips_note_and_block_rows() {
        let rows = [
            nav_row("a", 0, None, true),
            nav_row("note", 1, None, false),
            nav_row("block", 1, None, false),
            nav_row("b", 0, None, true),
        ];
        assert_eq!(navigate(&rows, Some("a"), NavKey::Down), focus("b"));
        assert_eq!(navigate(&rows, Some("b"), NavKey::Down), NavOutcome::Stay);
    }

    #[test]
    fn up_on_first_row_returns_to_filter() {
        let rows = [
            nav_row("note", 0, None, false),
            nav_row("a", 0, None, true),
            nav_row("b", 0, None, true),
        ];
        assert_eq!(navigate(&rows, Some("a"), NavKey::Up), NavOutcome::ToFilter);
        assert_eq!(navigate(&rows, Some("b"), NavKey::Up), focus("a"));
    }

    #[test]
    fn right_opens_then_enters() {
        let closed = [
            nav_row("a", 0, Some(false), true),
            nav_row("c", 1, None, true),
        ];
        assert_eq!(
            navigate(&closed, Some("a"), NavKey::Right),
            NavOutcome::Toggle("a".into())
        );

        let open = [
            nav_row("a", 0, Some(true), true),
            nav_row("c", 1, None, true),
        ];
        assert_eq!(navigate(&open, Some("a"), NavKey::Right), focus("c"));

        let empty = [
            nav_row("a", 0, Some(true), true),
            nav_row("d", 0, None, true),
        ];
        assert_eq!(navigate(&empty, Some("a"), NavKey::Right), NavOutcome::Stay);
    }

    #[test]
    fn left_closes_then_climbs_to_parent() {
        let rows = [
            nav_row("p", 0, Some(true), true),
            nav_row("a", 1, Some(true), true),
            nav_row("c", 2, None, true),
        ];
        assert_eq!(
            navigate(&rows, Some("a"), NavKey::Left),
            NavOutcome::Toggle("a".into())
        );
        assert_eq!(navigate(&rows, Some("c"), NavKey::Left), focus("a"));

        let closed = [
            nav_row("p", 0, Some(true), true),
            nav_row("a", 1, Some(false), true),
        ];
        assert_eq!(navigate(&closed, Some("a"), NavKey::Left), focus("p"));
    }

    #[test]
    fn left_on_top_level_closed_row_stays() {
        let rows = [
            nav_row("a", 0, Some(false), true),
            nav_row("b", 0, None, true),
        ];
        assert_eq!(navigate(&rows, Some("a"), NavKey::Left), NavOutcome::Stay);
        assert_eq!(navigate(&rows, Some("b"), NavKey::Left), NavOutcome::Stay);
    }

    #[test]
    fn match_range_finds_the_first_case_insensitive_match() {
        assert_eq!(match_range("Orders", "ord"), Some(0..3));
        assert_eq!(match_range("customer_orders", " ORD "), Some(9..12));
        assert_eq!(match_range("order_orders", "ord"), Some(0..3));
        // Byte offsets past a multi-byte char.
        assert_eq!(match_range("Ärger_ärger", "är"), Some(0..3));
        assert_eq!(match_range("xÄr", "är"), Some(1..4));
        assert_eq!(match_range("orders", "x"), None);
        assert_eq!(match_range("orders", "  "), None);
        assert_eq!(match_range("or", "ord"), None);
    }

    /// Run with `cargo test -p manta-app --lib --release size_check -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn size_check_5x500() {
        let c = conn("c1", EngineKind::Postgres);
        let mut m = maps();
        let dbs: Vec<String> = (0..5).map(|i| format!("db{i}")).collect();
        m.0.insert("c1".into(), Loadable::Ready(dbs.clone()));
        let mut toggled = set(&[uid("c1")]);
        for db in &dbs {
            let key = WorktreeKey::new("c1", db.as_str());
            let tables: Vec<String> = (0..500).map(|i| format!("t_{i}")).collect();
            let views: Vec<String> = (0..5).map(|i| format!("v_{i}")).collect();
            m.1.insert(
                key.clone(),
                Loadable::Ready(vec![SchemaGroup {
                    schema: None,
                    kinds: vec![
                        kind("table", &tables.iter().map(String::as_str).collect::<Vec<_>>()),
                        kind("view", &views.iter().map(String::as_str).collect::<Vec<_>>()),
                    ],
                }]),
            );
            let routines = (0..50).map(|i| seq(&format!("s_{i}"), None)).collect();
            m.2.insert(key, Loadable::Ready(routines));
            toggled.insert(uid(&format!("c1|{db}")));
        }
        for q in ["", "t_4"] {
            let n = 50;
            let one = || build_rows(&input(vec![ungrouped(&c)], &m), &toggled, q).rows.len();
            std::hint::black_box(one());
            let start = std::time::Instant::now();
            let mut rows = 0;
            for _ in 0..n {
                rows = std::hint::black_box(one());
            }
            println!("build_rows query {q:?}: {rows} rows, {:?}/call", start.elapsed() / n);
        }
        // changed_span over the full list: identical rows, and one database collapsed.
        let old = build_rows(&input(vec![ungrouped(&c)], &m), &toggled, "").rows;
        let same = build_rows(&input(vec![ungrouped(&c)], &m), &toggled, "").rows;
        let mut collapsed = toggled.clone();
        collapsed.remove(&uid("c1|db2"));
        let less = build_rows(&input(vec![ungrouped(&c)], &m), &collapsed, "").rows;
        for (name, new) in [("identical", &same), ("one db collapsed", &less)] {
            let n = 1000;
            std::hint::black_box(changed_span(&old, new));
            let start = std::time::Instant::now();
            for _ in 0..n {
                std::hint::black_box(changed_span(std::hint::black_box(&old), new));
            }
            println!("changed_span {name}: {} -> {} rows, {:?}/call", old.len(), new.len(), start.elapsed() / n);
        }
        // Stand-in for Shell::db_extras' pure part (clones per listed database; the real one
        // reads Shell fields so it needs GPUI): 10 saved, 20 linked files, 5 folders x 4 refs.
        let src: Vec<(String, String)> = (0..10).map(|i| (format!("id{i}"), format!("saved {i}"))).collect();
        let files: Vec<String> = (0..20).map(|i| format!("sql/file_{i}.sql")).collect();
        let folders: std::collections::BTreeMap<String, Vec<String>> = (0..5)
            .map(|i| (format!("f{i}"), (0..4).map(|j| format!("t_{j}")).collect()))
            .collect();
        let build = || {
            let mut out = HashMap::new();
            for db in &dbs {
                out.insert(
                    WorktreeKey::new("c1", db.as_str()),
                    DbExtras {
                        saved: src.iter().map(|(a, b)| (a.clone(), b.clone())).collect(),
                        linked_files: files.to_vec(),
                        folders: folders.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    },
                );
            }
            out
        };
        std::hint::black_box(build());
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(build());
        }
        println!("db_extras stand-in (5 dbs): {:?}/call", start.elapsed() / 1000);
    }
}
