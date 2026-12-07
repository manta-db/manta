//! GPUI-free database Compare & Sync domain types and diff/SQL engines.

pub mod presets;
pub mod row_diff;
pub mod row_sql;
pub mod schema_diff;
pub mod schema_sql;

use manta_core::connection::{AccessMode, EngineKind, EnvTag};
use serde::{Deserialize, Serialize};

/// Active comparison mode in a Compare & Sync tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareMode {
    #[default]
    Schema,
    Rows,
}

/// Difference classification between Source and Target endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffStatus {
    OnlySource,
    Different,
    OnlyTarget,
    Identical,
}

/// Connection, database, and optional schema identifying one compare endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointSpec {
    pub connection_id: String,
    pub connection_name: String,
    pub engine: EngineKind,
    pub env_tag: EnvTag,
    pub access_mode: AccessMode,
    pub database: String,
    /// Active PostgreSQL schema (e.g. `Some("public")`); `None` on MySQL/MariaDB/SQLite.
    pub schema: Option<String>,
}

/// Whether automated sync SQL generation and execution are allowed for the active endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncCapability {
    Full,
    CrossEngineReadOnly,
    TargetReadOnly,
}

/// Returns `true` when `source` and `target` share a compatible SQL DDL dialect for automated schema sync.
pub fn engines_schema_sync_compatible(source: EngineKind, target: EngineKind) -> bool {
    matches!(
        (source, target),
        (EngineKind::Postgres, EngineKind::Postgres)
            | (EngineKind::Sqlite, EngineKind::Sqlite)
            | (
                EngineKind::MySql | EngineKind::MariaDb,
                EngineKind::MySql | EngineKind::MariaDb
            )
    )
}

/// Determines the sync capability for `mode` given `source` and `target` endpoint policies.
pub fn sync_capability(
    mode: CompareMode,
    source: &EndpointSpec,
    target: &EndpointSpec,
) -> SyncCapability {
    if target.access_mode == AccessMode::ReadOnly {
        SyncCapability::TargetReadOnly
    } else if mode == CompareMode::Schema
        && !engines_schema_sync_compatible(source.engine, target.engine)
    {
        SyncCapability::CrossEngineReadOnly
    } else {
        SyncCapability::Full
    }
}
