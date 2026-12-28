//! GPUI-free model of the object explorer: async load states and the
//! `Schemas -> kinds -> objects` grouping shown under a database.

use crate::i18n::tr;
use crate::trf;
use std::collections::BTreeMap;
use std::fmt;

use manta_core::MantaError;
use manta_core::driver::{ObjectSchema, RoutineInfo, RoutineKind};

/// State of a value fetched off the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loadable<T> {
    Loading,
    Ready(T),
    Failed(LoadError),
}

impl<T> From<Result<T, LoadError>> for Loadable<T> {
    fn from(result: Result<T, LoadError>) -> Self {
        match result {
            Ok(value) => Self::Ready(value),
            Err(err) => Self::Failed(err),
        }
    }
}

/// Connection state of a sidebar row, derived from its database-list load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnStatus {
    NotConnected,
    Connecting,
    Connected,
    HostKey,
    Error,
}

impl ConnStatus {
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::NotConnected => tr("Not connected"),
            Self::Connecting => tr("Connecting…"),
            Self::Connected => tr("Connected"),
            Self::HostKey => tr("SSH host key"),
            Self::Error => tr("Connection error"),
        }
    }
}

pub fn conn_status<T>(state: Option<&Loadable<T>>) -> ConnStatus {
    match state {
        None => ConnStatus::NotConnected,
        Some(Loadable::Loading) => ConnStatus::Connecting,
        Some(Loadable::Ready(_)) => ConnStatus::Connected,
        Some(Loadable::Failed(LoadError::HostKeyUnknown { .. })) => ConnStatus::HostKey,
        Some(Loadable::Failed(_)) => ConnStatus::Error,
    }
}

/// Why a load failed. Host-key problems are kept typed so the UI can offer to trust the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    HostKeyUnknown {
        host: String,
        port: u16,
        fingerprint: String,
        public_key_openssh: String,
    },
    HostKeyMismatch {
        host: String,
        port: u16,
        fingerprint: String,
    },
    /// The error's display text (never contains secrets).
    Other(String),
}

impl From<MantaError> for LoadError {
    fn from(err: MantaError) -> Self {
        match err {
            MantaError::SshHostKeyUnknown {
                host,
                port,
                fingerprint,
                public_key_openssh,
            } => Self::HostKeyUnknown {
                host,
                port,
                fingerprint,
                public_key_openssh,
            },
            MantaError::SshHostKeyMismatch {
                host,
                port,
                fingerprint,
            } => Self::HostKeyMismatch {
                host,
                port,
                fingerprint,
            },
            other => Self::Other(other.to_string()),
        }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostKeyUnknown {
                host,
                port,
                fingerprint,
                ..
            } => f.write_str(&trf!(
                "unknown SSH host key for {host}:{port} ({fingerprint})",
                host = host,
                port = port,
                fingerprint = fingerprint
            )),
            Self::HostKeyMismatch {
                host,
                port,
                fingerprint,
            } => f.write_str(&trf!(
                "SSH host key mismatch for {host}:{port} ({fingerprint})",
                host = host,
                port = port,
                fingerprint = fingerprint
            )),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

/// Objects of one kind (e.g. all tables) within a schema, sorted by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindGroup {
    pub kind: String,
    pub objects: Vec<String>,
}

/// One schema's objects grouped by kind. `schema` is `None` for engines without schemas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaGroup {
    pub schema: Option<String>,
    pub kinds: Vec<KindGroup>,
}

/// Tables first, then views, then any other kind alphabetically.
fn kind_rank(kind: &str) -> (u8, &str) {
    match kind {
        "table" => (0, kind),
        "view" => (1, kind),
        _ => (2, kind),
    }
}

/// Object names keyed by ranked kind.
type ByKind<'a> = BTreeMap<(u8, &'a str), Vec<String>>;

/// Groups objects by schema (sorted), then kind, then name.
pub fn group_objects(objects: &[ObjectSchema]) -> Vec<SchemaGroup> {
    let mut by_schema: BTreeMap<Option<&str>, ByKind<'_>> = BTreeMap::new();
    for obj in objects {
        by_schema
            .entry(obj.schema.as_deref())
            .or_default()
            .entry(kind_rank(&obj.kind))
            .or_default()
            .push(obj.name.clone());
    }
    by_schema
        .into_iter()
        .map(|(schema, kinds)| SchemaGroup {
            schema: schema.map(str::to_string),
            kinds: kinds
                .into_iter()
                .map(|((_, kind), mut objects)| {
                    objects.sort();
                    KindGroup {
                        kind: kind.to_string(),
                        objects,
                    }
                })
                .collect(),
        })
        .collect()
}

/// One schema's routines of a single kind, sorted by `(name, signature)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineGroup {
    pub kind: RoutineKind,
    pub items: Vec<RoutineInfo>,
}

/// Per schema: groups in `RoutineKind` order, items sorted by (name, signature). Empty kinds omitted.
pub fn group_routines(routines: &[RoutineInfo]) -> BTreeMap<Option<String>, Vec<RoutineGroup>> {
    let mut by_schema: BTreeMap<Option<String>, BTreeMap<RoutineKind, Vec<RoutineInfo>>> =
        BTreeMap::new();
    for r in routines {
        by_schema
            .entry(r.schema.clone())
            .or_default()
            .entry(r.kind)
            .or_default()
            .push(r.clone());
    }
    by_schema
        .into_iter()
        .map(|(schema, kinds)| {
            let groups = kinds
                .into_iter()
                .map(|(kind, mut items)| {
                    items.sort_by(|a, b| (&a.name, &a.signature).cmp(&(&b.name, &b.signature)));
                    RoutineGroup { kind, items }
                })
                .collect();
            (schema, groups)
        })
        .collect()
}

/// Sorted union of schemas from object groups and routines.
pub fn tree_schemas(groups: &[SchemaGroup], routines: &[RoutineInfo]) -> Vec<Option<String>> {
    let mut schemas: Vec<Option<String>> = groups
        .iter()
        .map(|g| g.schema.clone())
        .chain(routines.iter().map(|r| r.schema.clone()))
        .collect();
    schemas.sort();
    schemas.dedup();
    schemas
}

/// Whether the tree under `database` shows a schema level. It is skipped when it would only
/// repeat the database: a single schema named like the database (SQLite's `main`, MySQL) or
/// none at all.
pub fn shows_schema_level(database: &str, groups: &[SchemaGroup]) -> bool {
    match groups {
        [only] => only.schema.as_deref().is_some_and(|s| s != database),
        _ => true,
    }
}

/// Plural, capitalized heading for an object kind: `table` -> `Tables`.
pub fn kind_heading(kind: &str) -> String {
    let known = match kind {
        "table" => tr("Tables"),
        "view" => tr("Views"),
        "materialized view" => tr("Materialized views"),
        "foreign table" => tr("Foreign tables"),
        "collection" => tr("Collections"),
        _ => "",
    };
    if !known.is_empty() {
        return known.into();
    }
    let mut chars = kind.chars();
    match chars.next() {
        Some(first) => format!("{}{}s", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Result of filtering the explorer sidebar across saved queries, database objects,
/// routines, and live agent sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredExplorer {
    pub query_active: bool,
    pub saved_query_ids: Vec<String>,
    pub schemas: Vec<SchemaGroup>,
    pub routines: Vec<RoutineInfo>,
    pub agent_session_ids: Vec<String>,
}

fn matches_qualified(schema: Option<&str>, name: &str, needle: &str) -> bool {
    name.to_lowercase().contains(needle)
        || schema.is_some_and(|s| format!("{s}.{name}").to_lowercase().contains(needle))
}

/// Case-insensitive substring filter over saved queries (by name), tables/views (by name or
/// `schema.name`), routines (by `display_name()` or `schema.name`), and live agents (by label).
pub fn filter_explorer_tree(
    query: &str,
    saved_queries: &[(String, String)],
    schemas: &[SchemaGroup],
    routines: &[RoutineInfo],
    agents: &[(String, String)],
) -> FilteredExplorer {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return FilteredExplorer {
            query_active: false,
            saved_query_ids: saved_queries.iter().map(|(id, _)| id.clone()).collect(),
            schemas: schemas.to_vec(),
            routines: routines.to_vec(),
            agent_session_ids: agents.iter().map(|(id, _)| id.clone()).collect(),
        };
    }

    let saved_query_ids = saved_queries
        .iter()
        .filter(|(_, name)| name.to_lowercase().contains(&needle))
        .map(|(id, _)| id.clone())
        .collect();

    let schemas = schemas
        .iter()
        .filter_map(|group| {
            let schema = group.schema.as_deref();
            let kinds: Vec<KindGroup> = group
                .kinds
                .iter()
                .filter_map(|kg| {
                    let objects: Vec<String> = kg
                        .objects
                        .iter()
                        .filter(|obj| matches_qualified(schema, obj, &needle))
                        .cloned()
                        .collect();
                    (!objects.is_empty()).then(|| KindGroup {
                        kind: kg.kind.clone(),
                        objects,
                    })
                })
                .collect();
            (!kinds.is_empty()).then(|| SchemaGroup {
                schema: group.schema.clone(),
                kinds,
            })
        })
        .collect();

    let routines = routines
        .iter()
        .filter(|r| matches_qualified(r.schema.as_deref(), &r.display_name(), &needle))
        .cloned()
        .collect();

    let agent_session_ids = agents
        .iter()
        .filter(|(_, label)| label.to_lowercase().contains(&needle))
        .map(|(id, _)| id.clone())
        .collect();

    FilteredExplorer {
        query_active: true,
        saved_query_ids,
        schemas,
        routines,
        agent_session_ids,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conn_status_maps_every_state() {
        let host_key = LoadError::HostKeyUnknown {
            host: "h".into(),
            port: 22,
            fingerprint: "f".into(),
            public_key_openssh: "k".into(),
        };
        let mismatch = LoadError::HostKeyMismatch { host: "h".into(), port: 22, fingerprint: "f".into() };
        let cases = [
            (None, ConnStatus::NotConnected, "Not connected"),
            (Some(Loadable::Loading), ConnStatus::Connecting, "Connecting…"),
            (Some(Loadable::Ready(())), ConnStatus::Connected, "Connected"),
            (Some(Loadable::Failed(host_key)), ConnStatus::HostKey, "SSH host key"),
            (Some(Loadable::Failed(mismatch)), ConnStatus::Error, "Connection error"),
        ];
        for (state, want, tip) in cases {
            let got = conn_status(state.as_ref());
            assert_eq!(got, want);
            assert_eq!(got.tooltip(), tip);
        }
    }

    fn routine(kind: RoutineKind, schema: &str, name: &str, sig: Option<&str>) -> RoutineInfo {
        RoutineInfo {
            kind,
            schema: Some(schema.into()),
            name: name.into(),
            signature: sig.map(str::to_string),
            table: None,
        }
    }

    #[test]
    fn group_routines_orders_kinds_and_names() {
        use RoutineKind::*;
        let b = routine(Trigger, "public", "b", None);
        let z = routine(Function, "public", "z", Some("int"));
        let a_int = routine(Function, "public", "a", Some("int"));
        let a_empty = routine(Function, "public", "a", Some(""));
        let s = routine(Sequence, "public", "s", None);
        let grouped = group_routines(&[
            b.clone(),
            z.clone(),
            a_int.clone(),
            a_empty.clone(),
            s.clone(),
        ]);
        assert_eq!(
            grouped[&Some("public".to_string())],
            [
                RoutineGroup {
                    kind: Function,
                    items: vec![a_empty, a_int, z]
                },
                RoutineGroup {
                    kind: Trigger,
                    items: vec![b]
                },
                RoutineGroup {
                    kind: Sequence,
                    items: vec![s]
                },
            ]
        );
    }

    #[test]
    fn tree_schemas_includes_routine_only_schema() {
        let groups = [SchemaGroup {
            schema: Some("public".into()),
            kinds: vec![],
        }];
        let routines = [
            routine(RoutineKind::Function, "public", "f", None),
            routine(RoutineKind::Function, "util", "g", None),
        ];
        assert_eq!(
            tree_schemas(&groups, &routines),
            [Some("public".to_string()), Some("util".to_string())]
        );
    }
}
