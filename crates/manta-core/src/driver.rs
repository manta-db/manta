//! Database driver contracts, schema/result types, and the driver registry.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use crate::{MantaError, Result};

/// High-level data model exposed by a database engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DataModel {
    #[default]
    Tabular,
    Document,
    KeyValue,
}

/// Capabilities advertised by a connected driver adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DriverCapabilities {
    pub data_model: DataModel,
    pub supports_schemas: bool,
    pub supports_transactions: bool,
    pub supports_explain: bool,
    pub supports_cancel: bool,
    pub supports_inline_edit: bool,
    pub supports_pagination: bool,
}

/// Sort direction for paginated table/object fetches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

/// Column sort specification for paginated data browsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortSpec {
    pub column: String,
    pub direction: SortDirection,
}

/// Request parameters for fetching a page of rows/documents/keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    pub object: String,
    pub limit: usize,
    pub offset: u64,
    pub sort: Option<SortSpec>,
    pub filter: Option<String>,
}

/// Typed cell or field value returned by driver queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    Json(serde_json::Value),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("NULL"),
            Self::Bool(v) => write!(f, "{v}"),
            Self::Int(v) => write!(f, "{v}"),
            Self::Float(v) => write!(f, "{v}"),
            Self::Text(v) => f.write_str(v),
            Self::Bytes(bytes) => write!(f, "<{} bytes>", bytes.len()),
            Self::Json(v) => write!(f, "{v}"),
        }
    }
}

/// Metadata describing a column in a table, view, or query result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub default_value: Option<String>,
}

/// Metadata describing an index on a database object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
}

/// Metadata describing a foreign key constraint on a database object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKeyInfo {
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
}

/// Detailed schema description for a single table, view, collection, or keyspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectSchema {
    pub name: String,
    pub schema: Option<String>,
    pub kind: String,
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub foreign_keys: Vec<ForeignKeyInfo>,
}

/// Schema summary for a database, optionally filtered to a single object.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SchemaSummary {
    pub database: String,
    pub objects: Vec<ObjectSchema>,
}

/// Tabular or structured result returned by read/write query execution.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct QueryResult {
    pub columns: Vec<ColumnInfo>,
    pub rows: Vec<Vec<Value>>,
    pub rows_affected: u64,
    pub execution_time_ms: u64,
    pub truncated: bool,
    pub total_count: Option<u64>,
}

/// Single inline cell modification keyed by primary key column/value pairs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellEdit {
    pub primary_key: Vec<(String, Value)>,
    pub column: String,
    pub new_value: Value,
}

/// Async database driver interface implemented per engine.
///
/// Cancellation is by dropping the future: dropping an unfinished `execute_read`,
/// `fetch_page`, `execute_write` or `apply_edits` future cancels exactly that execution
/// server-side (and never any other query on the same connection).
#[async_trait]
pub trait DriverAdapter: Send + Sync {
    /// Returns the engine handled by this adapter.
    fn engine(&self) -> EngineKind;

    /// Returns capability flags for this adapter.
    fn capabilities(&self) -> DriverCapabilities;

    /// Lists databases/catalogs accessible through this connection.
    async fn list_databases(&self) -> Result<Vec<String>>;

    /// Introspects schema metadata for a database or specific object.
    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary>;

    /// Fetches a paginated slice of rows/items from an object.
    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult>;

    /// Executes a read-only query, applying an optional row limit.
    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult>;

    /// Executes a mutating statement and returns execution metadata.
    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult>;

    /// Applies inline cell edits to a table and returns the number of updated rows.
    async fn apply_edits(&self, database: &str, table: &str, edits: &[CellEdit]) -> Result<u64>;

    /// Closes the underlying connection/pool cleanly.
    async fn close(&self) -> Result<()>;
}

/// Boxed future returned by a `DriverFactory`.
pub type DriverFuture = Pin<Box<dyn Future<Output = Result<Arc<dyn DriverAdapter>>> + Send>>;

/// Async factory creating a connected `DriverAdapter` from config and resolved secrets.
pub type DriverFactory =
    Arc<dyn Fn((ConnectionConfig, ResolvedSecrets)) -> DriverFuture + Send + Sync>;

/// Registry mapping `EngineKind` values to async driver factories.
#[derive(Default, Clone)]
pub struct DriverRegistry {
    factories: HashMap<EngineKind, DriverFactory>,
}

impl DriverRegistry {
    /// Creates an empty driver registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or replaces the factory for `engine`.
    pub fn register(&mut self, engine: EngineKind, factory: DriverFactory) {
        self.factories.insert(engine, factory);
    }

    /// Returns true if a driver factory is registered for `engine`.
    pub fn supports(&self, engine: EngineKind) -> bool {
        self.factories.contains_key(&engine)
    }

    /// Returns the registered factory for `engine`, if present.
    pub fn get(&self, engine: EngineKind) -> Option<&DriverFactory> {
        self.factories.get(&engine)
    }

    /// Connects to a database using the factory registered for `config.engine`.
    pub async fn connect(
        &self,
        config: ConnectionConfig,
        secrets: ResolvedSecrets,
    ) -> Result<Arc<dyn DriverAdapter>> {
        let engine = config.engine;
        let factory = self.factories.get(&engine).ok_or_else(|| {
            MantaError::Unsupported(format!("no driver registered for {engine:?}"))
        })?;
        factory((config, secrets)).await
    }
}

/// Resolves a live driver adapter for a saved connection id.
#[async_trait]
pub trait DriverProvider: Send + Sync {
    /// Returns the (possibly cached) driver adapter for `connection_id`.
    async fn driver(&self, connection_id: &str) -> Result<Arc<dyn DriverAdapter>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::EnvTag;

    #[tokio::test]
    async fn connect_returns_unsupported_for_unregistered_engine() {
        let reg = DriverRegistry::new();
        let cfg = ConnectionConfig::new("local-pg", EngineKind::Postgres, EnvTag::Local);
        let err = match reg.connect(cfg, ResolvedSecrets::default()).await {
            Ok(_) => panic!("expected unsupported error"),
            Err(err) => err,
        };
        assert!(matches!(err, MantaError::Unsupported(_)));
    }
}
