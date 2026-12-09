//! GPUI-free model of the sidebar tree: connection -> database -> objects, flattened to rows.

use std::collections::{HashMap, HashSet};

use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::driver::{RoutineInfo, RoutineKind};

use crate::explorer::{Loadable, SchemaGroup, group_routines, shows_schema_level, tree_schemas};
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
    Section { key: String, title: String },
    Connection { section: String, conn_id: String },
    Connecting { conn_id: String },
    ConnError { conn_id: String },
    Database { section: String, key: WorktreeKey },
    LoadingObjects { key: WorktreeKey },
    ObjectsError { key: WorktreeKey },
    NoObjects { key: WorktreeKey },
    SavedQueries { section: String, key: WorktreeKey },
    LinkedSql { section: String, key: WorktreeKey },
    TableFolders { section: String, key: WorktreeKey },
    Schema { key: WorktreeKey, schema: String },
    Kind { key: WorktreeKey, schema: Option<String>, kind: String, shown: usize, total: usize },
    Object { key: WorktreeKey, schema: Option<String>, name: String, object: String, kind: String },
    RoutineKind { key: WorktreeKey, schema: Option<String>, kind: RoutineKind, shown: usize, total: usize },
    Routine { key: WorktreeKey, routine: RoutineInfo },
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

/// Connections, databases, sequence headings and saved queries start closed.
// shortcut: counts `|` to tell connection/database ids from deeper ones, so a group name
// containing `|` misclassifies; upgrade by passing the row kind instead of the id.
pub fn default_open(id: &str) -> bool {
    if id.starts_with("sec:") {
        return true;
    }
    if id.matches('|').count() <= 2 {
        return false;
    }
    if id.ends_with("|saved") {
        return false;
    }
    !id.rsplit_once("|r:").is_some_and(|(_, tail)| tail.ends_with(":sequence"))
}

pub fn is_open(id: &str, toggled: &HashSet<String>) -> bool {
    default_open(id) ^ toggled.contains(id)
}

pub fn build_rows(input: &TreeInput<'_>, toggled: &HashSet<String>, _query: &str) -> TreeRows {
    let mut b = Builder { input, toggled, rows: Vec::new() };
    for section in &input.sections {
        b.section(section);
    }
    TreeRows { rows: b.rows, enter_target: None }
}

struct Builder<'a, 'i> {
    input: &'a TreeInput<'i>,
    toggled: &'a HashSet<String>,
    rows: Vec<TreeRow>,
}

impl Builder<'_, '_> {
    fn push(&mut self, id: String, depth: usize, kind: RowKind, open: Option<bool>, focusable: bool) {
        self.rows.push(TreeRow { id, depth, kind, open, focusable });
    }

    fn note(&mut self, parent: &str, depth: usize, kind: RowKind) {
        self.push(format!("{parent}|note"), depth, kind, None, false);
    }

    fn section(&mut self, s: &SectionInput<'_>) {
        if s.show_header {
            self.push(
                format!("sec:{}", s.key),
                0,
                RowKind::Section { key: s.key.clone(), title: s.title.clone() },
                Some(!s.collapsed),
                true,
            );
            if s.collapsed {
                return;
            }
        }
        let depth = usize::from(s.show_header);
        for conn in &s.conns {
            self.connection(&s.key, conn, depth);
        }
    }

    fn connection(&mut self, section: &str, conn: &ConnectionConfig, depth: usize) {
        let id = format!("{section}|{}", conn.id);
        let open = self.open_flag(&id);
        let kind = RowKind::Connection { section: section.into(), conn_id: conn.id.clone() };
        let dbs = self.input.databases.get(&conn.id);
        self.push(id.clone(), depth, kind, Some(open), true);
        if !open {
            return;
        }
        match dbs {
            None => {}
            Some(Loadable::Loading) => {
                self.note(&id, depth + 1, RowKind::Connecting { conn_id: conn.id.clone() })
            }
            Some(Loadable::Failed(_)) => {
                self.note(&id, depth + 1, RowKind::ConnError { conn_id: conn.id.clone() })
            }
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

    fn database(&mut self, section: &str, conn: &ConnectionConfig, db: &str, conn_row: &str, depth: usize) {
        let id = format!("{conn_row}|{db}");
        let key = WorktreeKey::new(conn.id.clone(), db);
        let open = self.open_flag(&id);
        self.push(
            id.clone(),
            depth,
            RowKind::Database { section: section.into(), key: key.clone() },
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
                self.push(sid, d, RowKind::SavedQueries { section: section.into(), key: key.clone() }, Some(o), false);
            }
            if !x.linked_files.is_empty() {
                self.push(format!("{id}|linked"), d, RowKind::LinkedSql { section: section.into(), key: key.clone() }, None, false);
            }
            if !x.folders.is_empty() {
                self.push(format!("{id}|folders"), d, RowKind::TableFolders { section: section.into(), key: key.clone() }, None, false);
            }
        }
        let routines: &[RoutineInfo] = match self.input.routines.get(&key) {
            Some(Loadable::Ready(r)) => r,
            _ => &[],
        };
        match self.input.objects.get(&key) {
            None | Some(Loadable::Loading) => self.note(&id, d, RowKind::LoadingObjects { key }),
            Some(Loadable::Failed(_)) => self.note(&id, d, RowKind::ObjectsError { key }),
            Some(Loadable::Ready(groups)) if groups.is_empty() && routines.is_empty() => {
                self.note(&id, d, RowKind::NoObjects { key })
            }
            Some(Loadable::Ready(groups)) => self.schemas(conn, db, &key, &id, groups, routines, d),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn schemas(
        &mut self,
        conn: &ConnectionConfig,
        db: &str,
        key: &WorktreeKey,
        db_id: &str,
        groups: &[SchemaGroup],
        routines: &[RoutineInfo],
        depth: usize,
    ) {
        let show_level = shows_schema_level(db, groups);
        let by_schema = group_routines(routines);
        for schema in tree_schemas(groups, routines) {
            let (sid, kd) = match (&schema, show_level) {
                (Some(name), true) => {
                    let sid = format!("{db_id}|s:{name}");
                    let open = self.open_flag(&sid);
                    self.push(
                        sid.clone(),
                        depth,
                        RowKind::Schema { key: key.clone(), schema: name.clone() },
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
            let kinds = groups.iter().filter(|g| g.schema == schema).flat_map(|g| &g.kinds);
            for k in kinds {
                let kid = format!("{sid}|k:{sname}:{}", k.kind);
                let open = self.open_flag(&kid);
                let n = k.objects.len();
                self.push(
                    kid,
                    kd,
                    RowKind::Kind { key: key.clone(), schema: schema.clone(), kind: k.kind.clone(), shown: n, total: n },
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
                            key: key.clone(),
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
                let open = self.open_flag(&rid);
                let n = g.items.len();
                self.push(
                    rid,
                    kd,
                    RowKind::RoutineKind { key: key.clone(), schema: schema.clone(), kind: g.kind, shown: n, total: n },
                    Some(open),
                    true,
                );
                if !open {
                    continue;
                }
                for r in &g.items {
                    self.push(
                        format!("{sid}|f:{}", r.display_name()),
                        kd + 1,
                        RowKind::Routine { key: key.clone(), routine: r.clone() },
                        None,
                        true,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection_org::{FAVORITES_SECTION_KEY, UNGROUPED_SECTION_KEY, group_section_key};
    use crate::explorer::KindGroup;
    use manta_core::connection::{EngineKind, EnvTag};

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
        TreeInput { sections, databases: &m.0, objects: &m.1, routines: &m.2, extras: &m.3 }
    }

    fn kind(kind: &str, objs: &[&str]) -> KindGroup {
        KindGroup { kind: kind.into(), objects: objs.iter().map(|s| s.to_string()).collect() }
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
            Loadable::Ready(vec![SchemaGroup { schema: None, kinds: vec![kind("table", &["orders", "users"])] }]),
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
        assert_eq!(build_rows(&input(vec![s], &m), &HashSet::new(), "").rows[0].depth, 0);
        s = ungrouped(&c);
        s.show_header = true;
        assert_eq!(build_rows(&input(vec![s], &m), &HashSet::new(), "").rows[1].depth, 1);
    }

    #[test]
    fn loading_and_failed_states_become_note_rows() {
        let c = conn("c1", EngineKind::MySql);
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Loading);
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &set(&[uid("c1")]), "").rows;
        assert_eq!(rows[1].kind, RowKind::Connecting { conn_id: "c1".into() });
        assert!(!rows[1].focusable);

        let key = WorktreeKey::new("c1", "shop");
        let mut m = maps();
        m.0.insert("c1".into(), Loadable::Ready(vec!["shop".into()]));
        m.1.insert(key.clone(), Loadable::Failed(crate::explorer::LoadError::Other("x".into())));
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &set(&[uid("c1"), uid("c1|shop")]), "").rows;
        assert_eq!(rows[2].kind, RowKind::ObjectsError { key });
        assert!(!rows[2].focusable);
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
            [uid("c1|shop|saved"), uid("c1|shop|linked"), uid("c1|shop|folders")]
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
                SchemaGroup { schema: Some("public".into()), kinds: vec![kind("table", &["a"])] },
                SchemaGroup { schema: Some("reporting".into()), kinds: vec![kind("view", &["v"])] },
            ]),
        );
        m.2.insert(key, Loadable::Ready(vec![seq("s", Some("public"))]));
        let rows = build_rows(&input(vec![ungrouped(&c)], &m), &set(&[uid("c1"), uid("c1|app")]), "").rows;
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
    fn toggling_a_default_open_node_closes_it() {
        assert!(is_open("a|b|c|k::table", &HashSet::new()));
        assert!(!is_open("a|b|c|k::table", &HashSet::from(["a|b|c|k::table".to_string()])));
        assert!(!is_open("a|b|c|r::sequence", &HashSet::new()));
        assert!(!is_open("a|b|c|saved", &HashSet::new()));
        assert!(!is_open("a|b", &HashSet::new()));
        assert!(!is_open("a|b|saved", &HashSet::new()));
    }
}
