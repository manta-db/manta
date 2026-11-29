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

/// Source table and column for a query-result column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnOrigin {
    /// MySQL schema / SQLite attached database name; None for PostgreSQL (same database).
    pub database: Option<String>,
    /// Driver object reference (`schema.name` on PostgreSQL, `name` elsewhere).
    pub table: String,
    pub column: String,
}

/// Metadata describing a column in a table, view, or query result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub default_value: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_auto_generated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ColumnOrigin>,
    /// True for GENERATED ALWAYS AS / virtual / stored computed columns (locked from alter).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_generated: bool,
    /// MySQL/MariaDB `ON UPDATE CURRENT_TIMESTAMP` (preserved on MODIFY/CHANGE COLUMN).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_update_expr: Option<String>,
}

/// Metadata describing an index on a database object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
    /// Constraint owning this index on PostgreSQL (e.g. UNIQUE constraint), so dropping
    /// emits `ALTER TABLE ... DROP CONSTRAINT` instead of failing with `ERROR 2BP01`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraint_name: Option<String>,
    /// True for non-droppable engine-managed / EXCLUDE-backed indexes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_immutable: bool,
}

/// Metadata describing a foreign key constraint on a database object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKeyInfo {
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referenced_database: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_delete: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_update: Option<String>,
}

/// A foreign key on another table that points at the inspected table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferencingKey {
    pub name: Option<String>,
    /// Driver object reference of the referencing (child) table.
    pub table: String,
    /// MySQL only: schema of the child table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// Child columns, paired by position with `referenced_columns` (columns of the inspected table).
    pub columns: Vec<String>,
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

/// What `stream_read` reads.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadSource {
    /// A read-only statement, as the Query tab runs it.
    Query(String),
    /// `SELECT *` from a driver object reference, with the Table tab's accepted filter and sort.
    Object {
        object: String,
        filter: Option<String>,
        sort: Option<SortSpec>,
    },
}

/// One message of a `stream_read` channel.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadBatch {
    Columns(Vec<ColumnInfo>),
    Rows(Vec<Vec<Value>>),
}

/// Single inline cell modification keyed by primary key column/value pairs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellEdit {
    pub primary_key: Vec<(String, Value)>,
    pub column: String,
    pub new_value: Value,
}

/// New row to insert. Omitted columns use the table's DEFAULT / NULL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowInsert {
    pub values: Vec<(String, Value)>,
}

/// Row to delete, keyed by primary key column/value pairs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowDelete {
    pub primary_key: Vec<(String, Value)>,
}

/// One staged table mutation executed atomically by [`DriverAdapter::apply_mutations`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RowMutation {
    Update(CellEdit),
    Insert(RowInsert),
    Delete(RowDelete),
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

    /// Lists foreign keys on other tables that reference `object`.
    async fn referencing_keys(&self, database: &str, object: &str) -> Result<Vec<ReferencingKey>> {
        let _ = (database, object);
        Ok(Vec::new())
    }

    /// Fetches a paginated slice of rows/items from an object.
    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult>;

    /// Executes a read-only query, applying an optional row limit.
    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult>;

    /// Streams a read to `tx`: `Columns` exactly once (even for zero rows), then `Rows`
    /// batches of 1..=`batch` rows, all inside one read-only transaction. Returns the
    /// number of rows sent. When `tx`'s receiver is gone it stops reading and returns
    /// `Ok` with the rows sent so far. Dropping the future cancels the query server-side,
    /// as for `execute_read`.
    async fn stream_read(
        &self,
        database: &str,
        source: ReadSource,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        let ReadSource::Query(sql) = source else {
            return Err(MantaError::Unsupported("streaming object reads".into()));
        };
        let result = self.execute_read(database, &sql, None).await?;
        if tx.send(ReadBatch::Columns(result.columns)).await.is_err() {
            return Ok(0);
        }
        let mut sent = 0u64;
        let mut rows = result.rows.into_iter();
        loop {
            let chunk: Vec<Vec<Value>> = rows.by_ref().take(batch.max(1)).collect();
            if chunk.is_empty() {
                return Ok(sent);
            }
            let n = chunk.len() as u64;
            if tx.send(ReadBatch::Rows(chunk)).await.is_err() {
                return Ok(sent);
            }
            sent += n;
        }
    }

    /// Executes a mutating statement and returns execution metadata.
    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult>;

    /// Applies inline cell edits to a table and returns the number of updated rows.
    async fn apply_edits(&self, database: &str, table: &str, edits: &[CellEdit]) -> Result<u64>;

    /// Applies mixed row mutations (updates, inserts, deletes) atomically in one transaction,
    /// returning the total affected rows.
    async fn apply_mutations(
        &self,
        database: &str,
        table: &str,
        mutations: &[RowMutation],
    ) -> Result<u64> {
        let _ = (database, table, mutations);
        Err(MantaError::Unsupported("row mutations".into()))
    }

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

    struct Mock(usize);

    #[async_trait]
    impl DriverAdapter for Mock {
        fn engine(&self) -> EngineKind {
            EngineKind::Sqlite
        }
        fn capabilities(&self) -> DriverCapabilities {
            unimplemented!()
        }
        async fn list_databases(&self) -> Result<Vec<String>> {
            unimplemented!()
        }
        async fn get_schema(&self, _: &str, _: Option<&str>) -> Result<SchemaSummary> {
            unimplemented!()
        }
        async fn fetch_page(&self, _: &str, _: PageRequest) -> Result<QueryResult> {
            unimplemented!()
        }
        async fn execute_read(&self, _: &str, _: &str, _: Option<usize>) -> Result<QueryResult> {
            let col = |n: &str| ColumnInfo {
                name: n.into(),
                data_type: "int".into(),
                nullable: true,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
            };
            Ok(QueryResult {
                columns: vec![col("a"), col("b")],
                rows: (0..self.0)
                    .map(|i| vec![Value::Int(i as i64), Value::Null])
                    .collect(),
                ..Default::default()
            })
        }
        async fn execute_write(&self, _: &str, _: &str) -> Result<QueryResult> {
            unimplemented!()
        }
        async fn apply_edits(&self, _: &str, _: &str, _: &[CellEdit]) -> Result<u64> {
            unimplemented!()
        }
        async fn close(&self) -> Result<()> {
            Ok(())
        }
    }

    async fn drain(n: usize) -> (Vec<ReadBatch>, Result<u64>) {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let res = Mock(n)
            .stream_read("db", ReadSource::Query("select".into()), 1000, tx)
            .await;
        let mut got = vec![];
        while let Some(m) = rx.recv().await {
            got.push(m);
        }
        (got, res)
    }

    #[tokio::test]
    async fn default_stream_read_sends_columns_then_chunks() {
        let (got, res) = drain(2500).await;
        assert_eq!(res.unwrap(), 2500);
        let lens: Vec<_> = got
            .iter()
            .map(|m| match m {
                ReadBatch::Columns(c) => ("c", c.len()),
                ReadBatch::Rows(r) => ("r", r.len()),
            })
            .collect();
        assert_eq!(lens, [("c", 2), ("r", 1000), ("r", 1000), ("r", 500)]);
    }

    #[tokio::test]
    async fn default_stream_read_zero_rows_sends_columns_only() {
        let (got, res) = drain(0).await;
        assert_eq!(res.unwrap(), 0);
        assert_eq!(got.len(), 1);
        assert!(matches!(got[0], ReadBatch::Columns(_)));
    }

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

    #[test]
    fn column_info_without_origin_serializes_unchanged() {
        let col = ColumnInfo {
            name: "a".into(),
            data_type: "int".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
        };
        let v = serde_json::to_value(&col).unwrap();
        let obj = v.as_object().unwrap();
        assert!(obj.get("origin").is_none());
        assert!(obj.get("is_auto_generated").is_none());
        assert!(obj.get("is_generated").is_none());
        assert!(obj.get("on_update_expr").is_none());
        let decoded: ColumnInfo = serde_json::from_str(
            r#"{"name":"a","data_type":"int","nullable":true,"is_primary_key":false,"default_value":null}"#,
        )
        .unwrap();
        assert_eq!(decoded.origin, None);
        assert!(!decoded.is_auto_generated);
        assert!(!decoded.is_generated);
        assert_eq!(decoded.on_update_expr, None);
    }

    #[test]
    fn index_info_without_constraint_metadata_serializes_unchanged() {
        let idx = IndexInfo {
            name: "idx_a".into(),
            columns: vec!["a".into()],
            is_unique: true,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
        };
        let v = serde_json::to_value(&idx).unwrap();
        let obj = v.as_object().unwrap();
        assert!(obj.get("constraint_name").is_none());
        assert!(obj.get("is_immutable").is_none());
        let decoded: IndexInfo = serde_json::from_str(
            r#"{"name":"idx_a","columns":["a"],"is_unique":true,"is_primary":false}"#,
        )
        .unwrap();
        assert_eq!(decoded.constraint_name, None);
        assert!(!decoded.is_immutable);
    }

    #[test]
    fn foreign_key_without_database_serializes_unchanged() {
        let fk = ForeignKeyInfo {
            name: Some("fk_a".into()),
            columns: vec!["a".into()],
            referenced_table: "b".into(),
            referenced_columns: vec!["id".into()],
            referenced_database: None,
            on_delete: None,
            on_update: None,
        };
        let v = serde_json::to_value(&fk).unwrap();
        let obj = v.as_object().unwrap();
        assert!(obj.get("referenced_database").is_none());
        assert!(obj.get("on_delete").is_none());
        assert!(obj.get("on_update").is_none());
        let decoded: ForeignKeyInfo = serde_json::from_str(
            r#"{"name":"fk_a","columns":["a"],"referenced_table":"b","referenced_columns":["id"]}"#,
        )
        .unwrap();
        assert_eq!(decoded.referenced_database, None);
        assert_eq!(decoded.on_delete, None);
        assert_eq!(decoded.on_update, None);
    }

    #[tokio::test]
    async fn default_referencing_keys_is_empty() {
        let keys = Mock(0).referencing_keys("db", "t").await.unwrap();
        assert!(keys.is_empty());
    }

    #[tokio::test]
    async fn default_apply_mutations_is_unsupported() {
        let err = Mock(0)
            .apply_mutations(
                "db",
                "t",
                &[RowMutation::Insert(RowInsert { values: vec![] })],
            )
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Unsupported(_)));
    }
}
