//! Database driver contracts, schema/result types, and the driver registry.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use crate::keyvalue::{
    KvApplyOutcome, KvBytes, KvCapabilities, KvDumpEntry, KvKeyChange, KvKeyInfo, KvReadRequest,
    KvRestoreOutcome, KvScanPage, KvScanRequest, KvValuePage,
};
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

/// Synthetic column alias used internally to transport SQLite `_rowid_` out-of-band.
pub const SQLITE_ROWID_COL: &str = "__manta_rowid__";
/// Synthetic column alias used internally to transport PostgreSQL `ctid` out-of-band.
pub const PG_CTID_COL: &str = "__manta_ctid__";

/// Request parameters for fetching a page of rows/documents/keys.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PageRequest {
    pub object: String,
    pub limit: usize,
    pub offset: u64,
    /// Sort keys in priority order; empty means unsorted.
    #[serde(default)]
    pub sort: Vec<SortSpec>,
    pub filter: Option<String>,
    /// When true, drivers that support hidden row identifiers (`rowid` on SQLite, `ctid` on
    /// PostgreSQL) return them in [`QueryResult::row_ids`] without adding a visible column.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_row_id: bool,
    /// Optional projection document (e.g. MongoDB `{ "name": 1, "email": 1 }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection: Option<String>,
    /// When true on Document engines, serialize documents in lossless Canonical Extended JSON.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub canonical_extjson: bool,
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Enum/set labels for enum/set columns (empty for non-enum or query-result columns).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<String>,
}

/// Metadata describing an index on a database object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Raw engine key specification JSON/expression (e.g. MongoDB `{ "email": 1 }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_spec: Option<String>,
    /// True when the index is sparse (only indexes documents containing the indexed field).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_sparse: bool,
    /// Optional TTL expiration in seconds (`expireAfterSeconds` on MongoDB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<i64>,
    /// Optional partial filter expression JSON/SQL (`partialFilterExpression` on MongoDB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_filter: Option<String>,
    /// Optional index storage size in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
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

/// Kind of a stored routine-like object, in sidebar order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutineKind {
    Function,
    Procedure,
    Trigger,
    Sequence,
    Event,
    Macro,
}

impl RoutineKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Procedure => "procedure",
            Self::Trigger => "trigger",
            Self::Sequence => "sequence",
            Self::Event => "event",
            Self::Macro => "macro",
        }
    }
}

/// A routine-like object listed by name only; the DDL is fetched lazily.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RoutineInfo {
    pub kind: RoutineKind,
    pub schema: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Owning table (driver object reference) for triggers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
}

impl RoutineInfo {
    /// `name(signature)` when a signature is known, else `name`.
    pub fn display_name(&self) -> String {
        match &self.signature {
            Some(sig) => format!("{}({sig})", self.name),
            None => self.name.clone(),
        }
    }
}

/// `name` is bare, `schema.name`, or (triggers) `<table ref>.name` / `<bare table>.name`.
/// Case-sensitive.
pub fn routine_matches(r: &RoutineInfo, name: &str) -> bool {
    if name == r.name {
        return true;
    }
    let Some(prefix) = name
        .strip_suffix(r.name.as_str())
        .and_then(|p| p.strip_suffix('.'))
    else {
        return false;
    };
    let table = r.table.as_deref();
    r.schema.as_deref() == Some(prefix)
        || table == Some(prefix)
        || table.and_then(|t| t.rsplit('.').next()) == Some(prefix)
}

/// A routine's definition text and engine-specific properties.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineDefinition {
    /// None = server hides the body (MySQL without SHOW_ROUTINE/ownership).
    pub ddl: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<(String, String)>,
}

/// A routine with its definition, when fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineDetail {
    #[serde(flatten)]
    pub info: RoutineInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<RoutineDefinition>,
}

/// Agent-facing schema output: the summary plus any requested routines.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SchemaResponse {
    #[serde(flatten)]
    pub summary: SchemaSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routines: Vec<RoutineDetail>,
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
    /// Hidden engine row identifier per row (`rowid` on SQLite, `ctid` on PostgreSQL) when
    /// requested via [`PageRequest::include_row_id`]. Empty when unavailable or unrequested.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub row_ids: Vec<Value>,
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
        sort: Vec<SortSpec>,
    },
}

/// One message of a `stream_read` channel.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadBatch {
    Columns(Vec<ColumnInfo>),
    Rows(Vec<Vec<Value>>),
}

/// Inline cell modification (optionally coalescing multiple columns of the same row) keyed
/// by primary key, unique key, engine row id, or full-row match predicate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellEdit {
    pub primary_key: Vec<(String, Value)>,
    pub column: String,
    pub new_value: Value,
    /// Additional `(column, value)` assignments coalesced onto the same row `UPDATE`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_sets: Vec<(String, Value)>,
    /// When true on MySQL/MariaDB, appends `LIMIT 1` to guard keyless all-column updates.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_one: bool,
    /// Field paths to remove from a document (`$unset` on MongoDB).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unset_columns: Vec<String>,
}

/// New row to insert. Omitted columns use the table's DEFAULT / NULL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowInsert {
    pub values: Vec<(String, Value)>,
}

/// Row to delete, keyed by primary key, unique key, engine row id, or full-row predicate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowDelete {
    pub primary_key: Vec<(String, Value)>,
    /// When true on MySQL/MariaDB, appends `LIMIT 1` to guard keyless all-column deletes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_one: bool,
}

/// One staged table mutation executed atomically by [`DriverAdapter::apply_mutations`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RowMutation {
    Update(CellEdit),
    Insert(RowInsert),
    Delete(RowDelete),
}

/// How [`DriverAdapter::import_rows`] reacts when a row fails to insert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowErrorPolicy {
    /// Roll back the entire transaction on the first failing row.
    #[default]
    Rollback,
    /// Stop at the first failing row while keeping previously committed rows (`!single_transaction`).
    StopKeep,
    /// Record each failing row and continue importing the remaining rows.
    Skip,
}

/// One row sent over the streaming import channel, tagged with its 1-based data row index.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedRow {
    pub row_number: u64,
    pub values: Vec<Value>,
}

/// Message sent over [`DriverAdapter::import_rows`]'s input channel.
///
/// Closing the channel without sending [`Self::Finish`] signals cancellation and rolls back.
#[derive(Debug, Clone, PartialEq)]
pub enum ImportBatchMsg {
    Batch(Vec<ImportedRow>),
    Finish,
}

/// Target and transaction configuration for [`DriverAdapter::import_rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowImportPlan {
    /// Optional `CREATE TABLE` DDL executed before inserting rows (New Table mode).
    pub create_table_sql: Option<String>,
    /// Driver object reference (`schema.table` on PostgreSQL, `table` elsewhere).
    pub target_table: String,
    /// Ordered target column names matching each row's `values`.
    pub columns: Vec<String>,
    /// Wrap all inserts in a single transaction.
    pub single_transaction: bool,
    /// Behavior when a row fails to insert.
    pub on_error: RowErrorPolicy,
}

/// One row that failed during [`DriverAdapter::import_rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedRow {
    /// 1-based data row number in the source file.
    pub row_number: u64,
    pub error: String,
}

/// Incremental progress emitted by [`DriverAdapter::import_rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowImportProgress {
    pub inserted: u64,
    pub failed: Vec<FailedRow>,
    /// Highest 1-based `row_number` completed by the driver in this progress step.
    pub last_row_number: u64,
}

/// Final summary returned by [`DriverAdapter::import_rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowImportOutcome {
    pub inserted: u64,
    pub failed_count: u64,
    pub rolled_back: bool,
    pub fatal_error: Option<FailedRow>,
}

/// One statement sent over [`DriverAdapter::import_sql`]'s input channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlChunk {
    /// 1-based statement index.
    pub index: u64,
    /// 1-based starting line number in the SQL file.
    pub line: u64,
    pub sql: String,
}

/// Message sent over [`DriverAdapter::import_sql`]'s input channel.
///
/// Closing the channel without sending [`Self::Finish`] signals cancellation and rolls back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlStreamMsg {
    Statement(SqlChunk),
    Finish,
}

/// One statement that failed during [`DriverAdapter::import_sql`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedStatement {
    pub index: u64,
    pub line: u64,
    pub snippet: String,
    pub error: String,
}

/// Incremental progress emitted by [`DriverAdapter::import_sql`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlImportProgress {
    pub executed: u64,
    pub failed: Option<FailedStatement>,
}

/// Final summary returned by [`DriverAdapter::import_sql`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlImportOutcome {
    pub executed: u64,
    pub failed_count: u64,
    pub rolled_back: bool,
    pub fatal_error: Option<FailedStatement>,
}

/// Per-statement outcome recorded during [`DriverAdapter::execute_script`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScriptStatementOutcome {
    /// 1-based statement index in the executed script.
    pub index: usize,
    /// Compact single-line SQL preview for result tabs and summary rows.
    pub sql_preview: String,
    /// Rows affected by this statement (writes/DML).
    pub rows_affected: u64,
    /// Statement execution time in milliseconds.
    pub execution_time_ms: u64,
    /// Result set returned by this statement, if any.
    pub result: Option<QueryResult>,
}

/// Builds a compact single-line SQL preview (collapsed whitespace, max ~60 chars).
pub fn script_sql_preview(sql: &str) -> String {
    let mut out = String::new();
    for word in sql.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() >= 60 {
            let truncated: String = out.chars().take(59).collect();
            return format!("{truncated}…");
        }
    }
    out
}

/// Summary returned by [`DriverAdapter::execute_script`] for a multi-statement Query tab run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScriptRunResult {
    pub statements_executed: u64,
    pub total_rows_affected: u64,
    pub execution_time_ms: u64,
    /// Result of the last statement in the script that returned columns/rows, if any.
    pub last_result: Option<QueryResult>,
    /// Ordered per-statement outcomes (including every statement's result set and timing).
    pub outcomes: Vec<ScriptStatementOutcome>,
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

    /// Lists routines, triggers, sequences, events and macros in `database` (names only).
    async fn list_routines(&self, database: &str) -> Result<Vec<RoutineInfo>> {
        let _ = database;
        Ok(Vec::new())
    }

    /// Fetches the definition of `routine`. `Ok(None)` when the object no longer exists.
    async fn routine_definition(
        &self,
        database: &str,
        routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        let _ = (database, routine);
        Err(MantaError::Unsupported("routine definitions".into()))
    }

    /// Fetches the `CREATE VIEW` DDL for `name`. `Ok(None)` when the view does not exist.
    async fn view_definition(
        &self,
        database: &str,
        schema: Option<&str>,
        name: &str,
    ) -> Result<Option<String>> {
        let _ = (database, schema, name);
        Err(MantaError::Unsupported("view definitions".into()))
    }

    /// Returns one `SCAN` page of keys with their type and TTL.
    async fn kv_scan(&self, database: &str, req: KvScanRequest) -> Result<KvScanPage> {
        let _ = (database, req);
        Err(MantaError::Unsupported("key-value access".into()))
    }

    /// Reads one page of a key's value.
    async fn kv_read(&self, database: &str, req: KvReadRequest) -> Result<KvValuePage> {
        let _ = (database, req);
        Err(MantaError::Unsupported("key-value access".into()))
    }

    /// Reads the type, TTL and length of `key` without its value; `None` if the key does not exist.
    /// The length is `None` where the server cannot tell it cheaply.
    async fn kv_describe(
        &self,
        database: &str,
        key: &KvBytes,
    ) -> Result<Option<(KvKeyInfo, Option<u64>)>> {
        let _ = (database, key);
        Err(MantaError::Unsupported("key-value access".into()))
    }

    /// Applies all changes to one key atomically.
    async fn kv_apply(&self, database: &str, change: KvKeyChange) -> Result<KvApplyOutcome> {
        let _ = (database, change);
        Err(MantaError::Unsupported("key-value access".into()))
    }

    /// Deletes `keys` and returns how many existed.
    async fn kv_delete(&self, database: &str, keys: &[KvBytes]) -> Result<u64> {
        let _ = (database, keys);
        Err(MantaError::Unsupported("key-value access".into()))
    }

    /// Serializes `keys` for backup.
    async fn kv_dump(&self, database: &str, keys: &[KvBytes]) -> Result<Vec<KvDumpEntry>> {
        let _ = (database, keys);
        Err(MantaError::Unsupported("key-value access".into()))
    }

    /// Restores dumped keys, replacing existing ones only when `replace` is set.
    async fn kv_restore(
        &self,
        database: &str,
        entries: &[KvDumpEntry],
        replace: bool,
    ) -> Result<KvRestoreOutcome> {
        let _ = (database, entries, replace);
        Err(MantaError::Unsupported("key-value access".into()))
    }

    /// The server that changes go to now, if Sentinel chooses it. For a cluster, a text that
    /// changes when a replica takes over slots. A job of several steps compares this: after a
    /// failover, the new server may lack the last changes.
    async fn kv_primary(&self, database: &str) -> Result<Option<String>> {
        let _ = database;
        Ok(None)
    }

    /// Goes up each time that another server process answers for `database` than before: the server
    /// was restarted, or its address leads to another one. What is read after that can lack keys
    /// that were there, so a backup or a delete that saw it go up must look for its keys again.
    fn kv_server_changes(&self, database: &str) -> u64 {
        let _ = database;
        0
    }

    /// The names for a question that every server with keys of `database` must answer, and who
    /// answers each: `name`, or for a cluster one like it for each primary. Fails if a primary
    /// cannot be asked.
    async fn kv_names_everywhere(
        &self,
        database: &str,
        name: KvBytes,
    ) -> Result<Vec<(KvBytes, Option<String>)>> {
        let _ = database;
        Ok(vec![(name, None)])
    }

    /// Topology and optional server features.
    async fn kv_capabilities(&self) -> Result<KvCapabilities> {
        Err(MantaError::Unsupported("key-value access".into()))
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

    /// Executes an engine-native explain (e.g. BigQuery `dryRun` or `queryPlan`), returning
    /// `Ok(None)` when the engine uses SQL-wrapped `EXPLAIN` via `execute_read` instead.
    async fn explain_query(
        &self,
        database: &str,
        sql: &str,
        analyze: bool,
    ) -> Result<Option<QueryResult>> {
        let _ = (database, sql, analyze);
        Ok(None)
    }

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

    /// Streams rows from `rx` into `plan.target_table` on one dedicated connection, reporting
    /// progress and per-row failures to `progress_tx`. Closing `rx` without [`ImportBatchMsg::Finish`]
    /// cancels the import and rolls back any open transaction.
    async fn import_rows(
        &self,
        database: &str,
        plan: RowImportPlan,
        rx: tokio::sync::mpsc::Receiver<ImportBatchMsg>,
        progress_tx: tokio::sync::mpsc::Sender<RowImportProgress>,
    ) -> Result<RowImportOutcome> {
        let _ = (database, plan, rx, progress_tx);
        Err(MantaError::Unsupported("streaming row import".into()))
    }

    /// Streams SQL statements from `rx` on one dedicated connection (discarded from the pool on
    /// exit for pooled engines). Closing `rx` without [`SqlStreamMsg::Finish`] cancels and rolls back.
    async fn import_sql(
        &self,
        database: &str,
        single_transaction: bool,
        continue_on_error: bool,
        rx: tokio::sync::mpsc::Receiver<SqlStreamMsg>,
        progress_tx: tokio::sync::mpsc::Sender<SqlImportProgress>,
    ) -> Result<SqlImportOutcome> {
        let _ = (
            database,
            single_transaction,
            continue_on_error,
            rx,
            progress_tx,
        );
        Err(MantaError::Unsupported("streaming SQL import".into()))
    }

    /// Executes a multi-statement script sequentially on one connection, optionally wrapped in
    /// one transaction (`wrap_tx`), capturing the last row-bearing result (capped at `row_limit`).
    /// When `wrap_tx == false`, rejects and rolls back if the script leaves a transaction open.
    async fn execute_script(
        &self,
        database: &str,
        statements: &[String],
        wrap_tx: bool,
        row_limit: Option<usize>,
    ) -> Result<ScriptRunResult> {
        let _ = (database, statements, wrap_tx, row_limit);
        Err(MantaError::Unsupported(
            "multi-statement script execution".into(),
        ))
    }

    /// Closes the underlying connection/pool cleanly.
    async fn close(&self) -> Result<()>;
}

/// Refreshed OAuth2 token bundle persisted back to the connection's secret store.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthTokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: i64,
}

impl fmt::Debug for OAuthTokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokenSet")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &if self.refresh_token.is_some() {
                    "<redacted>"
                } else {
                    "<none>"
                },
            )
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Callback invoked by OAuth-backed drivers to persist refreshed tokens to keyring storage.
pub type TokenPersistFn = Arc<dyn Fn(OAuthTokenSet) -> Result<()> + Send + Sync>;

/// Runtime context supplied alongside `(ConnectionConfig, ResolvedSecrets)` when connecting.
#[derive(Clone, Default)]
pub struct ConnectContext {
    pub token_persist: Option<TokenPersistFn>,
}

impl fmt::Debug for ConnectContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectContext")
            .field("token_persist", &self.token_persist.as_ref().map(|_| "<fn>"))
            .finish()
    }
}

/// Boxed future returned by a `DriverFactory`.
pub type DriverFuture = Pin<Box<dyn Future<Output = Result<Arc<dyn DriverAdapter>>> + Send>>;

/// Async factory creating a connected `DriverAdapter` from config and resolved secrets.
pub type DriverFactory =
    Arc<dyn Fn((ConnectionConfig, ResolvedSecrets)) -> DriverFuture + Send + Sync>;

/// Context-aware async factory creating a connected `DriverAdapter` from config,
/// resolved secrets, and [`ConnectContext`].
pub type ContextDriverFactory =
    Arc<dyn Fn((ConnectionConfig, ResolvedSecrets, ConnectContext)) -> DriverFuture + Send + Sync>;

/// Registry mapping `EngineKind` values to async driver factories.
#[derive(Default, Clone)]
pub struct DriverRegistry {
    factories: HashMap<EngineKind, DriverFactory>,
    context_factories: HashMap<EngineKind, ContextDriverFactory>,
}

impl DriverRegistry {
    /// Creates an empty driver registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers or replaces the factory for `engine`.
    pub fn register(&mut self, engine: EngineKind, factory: DriverFactory) {
        self.context_factories.remove(&engine);
        self.factories.insert(engine, factory);
    }

    /// Registers or replaces a context-aware factory for `engine`.
    pub fn register_with_context(&mut self, engine: EngineKind, factory: ContextDriverFactory) {
        self.factories.remove(&engine);
        self.context_factories.insert(engine, factory);
    }

    /// Returns true if a driver factory is registered for `engine`.
    pub fn supports(&self, engine: EngineKind) -> bool {
        self.factories.contains_key(&engine) || self.context_factories.contains_key(&engine)
    }

    /// Returns the registered factory for `engine`, if present.
    pub fn get(&self, engine: EngineKind) -> Option<&DriverFactory> {
        self.factories.get(&engine)
    }

    /// Connects to a database using the factory registered for `config.engine` with a default
    /// [`ConnectContext`].
    pub async fn connect(
        &self,
        config: ConnectionConfig,
        secrets: ResolvedSecrets,
    ) -> Result<Arc<dyn DriverAdapter>> {
        self.connect_with_context(config, secrets, ConnectContext::default())
            .await
    }

    /// Connects to a database using the factory registered for `config.engine`, passing `ctx`
    /// to context-aware factories.
    pub async fn connect_with_context(
        &self,
        config: ConnectionConfig,
        secrets: ResolvedSecrets,
        ctx: ConnectContext,
    ) -> Result<Arc<dyn DriverAdapter>> {
        let engine = config.engine;
        if let Some(factory) = self.context_factories.get(&engine) {
            return factory((config, secrets, ctx)).await;
        }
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

    /// Whether `connection_id` currently has an open connection. Defaults to `false`.
    fn is_connected(&self, _connection_id: &str) -> bool {
        false
    }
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
                enum_values: Vec::new(),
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
            enum_values: Vec::new(),
        };
        let v = serde_json::to_value(&col).unwrap();
        let obj = v.as_object().unwrap();
        assert!(obj.get("origin").is_none());
        assert!(obj.get("is_auto_generated").is_none());
        assert!(obj.get("is_generated").is_none());
        assert!(obj.get("on_update_expr").is_none());
        assert!(obj.get("enum_values").is_none());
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
    fn column_info_deserializes_without_enum_values() {
        let json = r#"{"name":"id","data_type":"int4","nullable":false,"is_primary_key":true,"default_value":null}"#;
        let col: ColumnInfo = serde_json::from_str(json).unwrap();
        assert!(col.enum_values.is_empty());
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
            key_spec: None,
            is_sparse: false,
            ttl_seconds: None,
            partial_filter: None,
            size_bytes: None,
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

    #[test]
    fn keyless_mutation_fields_are_serde_backwards_compatible() {
        let req: PageRequest =
            serde_json::from_str(r#"{"object":"notes","limit":50,"offset":0}"#).unwrap();
        assert!(!req.include_row_id);
        let req_v = serde_json::to_value(&req).unwrap();
        assert!(req_v.get("include_row_id").is_none());

        let res: QueryResult = serde_json::from_str(
            r#"{"columns":[],"rows":[],"rows_affected":0,"truncated":false,"execution_time_ms":1}"#,
        )
        .unwrap();
        assert!(res.row_ids.is_empty());
        let res_v = serde_json::to_value(&res).unwrap();
        assert!(res_v.get("row_ids").is_none());

        let edit: CellEdit = serde_json::from_str(
            r#"{"primary_key":[["id",{"Int":1}]],"column":"name","new_value":{"Text":"a"}}"#,
        )
        .unwrap();
        assert!(edit.extra_sets.is_empty());
        assert!(!edit.limit_one);
        let edit_v = serde_json::to_value(&edit).unwrap();
        assert!(edit_v.get("extra_sets").is_none());
        assert!(edit_v.get("limit_one").is_none());

        let del: RowDelete = serde_json::from_str(r#"{"primary_key":[["id",{"Int":1}]]}"#).unwrap();
        assert!(!del.limit_one);
        let del_v = serde_json::to_value(&del).unwrap();
        assert!(del_v.get("limit_one").is_none());
    }

    #[test]
    fn page_request_and_cell_edit_backward_compat_json() {
        let req: PageRequest =
            serde_json::from_str(r#"{"object":"users","limit":50,"offset":0}"#).unwrap();
        assert_eq!(req.projection, None);
        assert!(!req.canonical_extjson);
        let req_v = serde_json::to_value(&req).unwrap();
        assert!(req_v.get("projection").is_none());
        assert!(req_v.get("canonical_extjson").is_none());

        let idx: IndexInfo = serde_json::from_str(
            r#"{"name":"email_1","columns":["email"],"is_unique":true,"is_primary":false}"#,
        )
        .unwrap();
        assert_eq!(idx.key_spec, None);
        assert!(!idx.is_sparse);
        assert_eq!(idx.ttl_seconds, None);
        assert_eq!(idx.partial_filter, None);
        assert_eq!(idx.size_bytes, None);
        let idx_v = serde_json::to_value(&idx).unwrap();
        for key in [
            "key_spec",
            "is_sparse",
            "ttl_seconds",
            "partial_filter",
            "size_bytes",
        ] {
            assert!(idx_v.get(key).is_none(), "expected {key} to be omitted");
        }

        let edit: CellEdit = serde_json::from_str(
            r#"{"primary_key":[["_id",{"Text":"1"}]],"column":"name","new_value":{"Text":"Alice"}}"#,
        )
        .unwrap();
        assert!(edit.unset_columns.is_empty());
        let edit_v = serde_json::to_value(&edit).unwrap();
        assert!(edit_v.get("unset_columns").is_none());
    }

    fn routine(kind: RoutineKind, name: &str) -> RoutineInfo {
        RoutineInfo {
            kind,
            schema: Some("public".into()),
            name: name.into(),
            signature: None,
            table: None,
        }
    }

    #[test]
    fn routine_matches_bare_qualified_and_trigger_table() {
        let f = routine(RoutineKind::Function, "calc");
        assert!(routine_matches(&f, "calc"));
        assert!(routine_matches(&f, "public.calc"));
        assert!(!routine_matches(&f, "other.calc"));
        assert!(!routine_matches(&f, "Calc"));
        let t = RoutineInfo {
            table: Some("public.orders".into()),
            ..routine(RoutineKind::Trigger, "audit")
        };
        assert!(routine_matches(&t, "audit"));
        assert!(routine_matches(&t, "public.audit"));
        assert!(routine_matches(&t, "public.orders.audit"));
        assert!(routine_matches(&t, "orders.audit"));
        assert!(!routine_matches(&t, "Audit"));
        assert!(!routine_matches(&t, "other.orders.audit"));
    }

    #[test]
    fn schema_response_omits_empty_routines() {
        let v = serde_json::to_value(SchemaResponse::default()).unwrap();
        assert!(v.get("routines").is_none());
        assert!(v.get("database").is_some() && v.get("objects").is_some());
    }

    #[test]
    fn routine_detail_flattens_info() {
        let d = RoutineDetail {
            info: RoutineInfo {
                signature: Some("int".into()),
                ..routine(RoutineKind::Function, "calc")
            },
            definition: None,
        };
        assert_eq!(
            serde_json::to_value(d).unwrap(),
            serde_json::json!({"kind":"function","schema":"public","name":"calc","signature":"int"})
        );
    }

    #[test]
    fn schema_response_round_trips_with_routine_definition() {
        let json = serde_json::json!({
            "database": "db",
            "objects": [],
            "routines": [{
                "kind": "function", "schema": "public", "name": "calc",
                "definition": {"ddl": "CREATE FUNCTION calc()"}
            }]
        });
        let r: SchemaResponse = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(r.routines[0].info.name, "calc");
        assert_eq!(
            r.routines[0].definition.as_ref().unwrap().ddl.as_deref(),
            Some("CREATE FUNCTION calc()")
        );
        assert_eq!(serde_json::to_value(&r).unwrap(), json);
    }

    #[tokio::test]
    async fn default_list_routines_is_empty() {
        assert!(Mock(0).list_routines("db").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn default_routine_definition_is_unsupported() {
        let r = routine(RoutineKind::Function, "calc");
        let err = Mock(0).routine_definition("db", &r).await.unwrap_err();
        assert!(matches!(err, MantaError::Unsupported(_)));
    }

    #[tokio::test]
    async fn default_explain_query_returns_none() {
        let res = Mock(0).explain_query("main", "SELECT 1", false).await.unwrap();
        assert_eq!(res, None);
    }

    #[test]
    fn oauth_token_set_debug_redacts_tokens() {
        let tokens = OAuthTokenSet {
            access_token: "secret-access-token".into(),
            refresh_token: Some("secret-refresh-token".into()),
            expires_at: 1_750_000_000,
        };
        let debug = format!("{tokens:?}");
        assert!(!debug.contains("secret-access-token"));
        assert!(!debug.contains("secret-refresh-token"));
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains("1750000000"));
    }

    #[tokio::test]
    async fn registry_with_context_forwards_token_persist_and_connect_defaults_to_none() {
        use std::sync::Mutex;

        let persisted: Arc<Mutex<Vec<OAuthTokenSet>>> = Arc::new(Mutex::new(Vec::new()));
        let mut reg = DriverRegistry::new();
        reg.register_with_context(
            EngineKind::Postgres,
            Arc::new(|(_cfg, _secrets, ctx)| {
                Box::pin(async move {
                    if let Some(persist) = ctx.token_persist {
                        persist(OAuthTokenSet {
                            access_token: "acc".into(),
                            refresh_token: Some("ref".into()),
                            expires_at: 1_750_000_000,
                        })?;
                    }
                    Ok(Arc::new(Mock(0)) as Arc<dyn DriverAdapter>)
                })
            }),
        );
        assert!(reg.supports(EngineKind::Postgres));

        let cfg = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Local);
        // Plain `connect` passes `token_persist: None`.
        reg.connect(cfg.clone(), ResolvedSecrets::default())
            .await
            .unwrap();
        assert!(persisted.lock().unwrap().is_empty());

        // `connect_with_context` forwards `token_persist: Some(...)`.
        let sink = persisted.clone();
        let ctx = ConnectContext {
            token_persist: Some(Arc::new(move |tokens| {
                sink.lock().unwrap().push(tokens);
                Ok(())
            })),
        };
        reg.connect_with_context(cfg, ResolvedSecrets::default(), ctx)
            .await
            .unwrap();
        assert_eq!(persisted.lock().unwrap().len(), 1);
        assert_eq!(persisted.lock().unwrap()[0].access_token, "acc");
    }
}
