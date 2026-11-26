//! GPUI-free model of the object explorer: async load states and the
//! `Schemas -> kinds -> objects` grouping shown under a database.

use std::collections::BTreeMap;
use std::fmt;

use manta_core::MantaError;
use manta_core::driver::ObjectSchema;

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
            } => write!(f, "unknown SSH host key for {host}:{port} ({fingerprint})"),
            Self::HostKeyMismatch {
                host,
                port,
                fingerprint,
            } => write!(f, "SSH host key mismatch for {host}:{port} ({fingerprint})"),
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
    let mut chars = kind.chars();
    match chars.next() {
        Some(first) => format!("{}{}s", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}
