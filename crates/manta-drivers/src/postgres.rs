//! PostgreSQL / Redshift / QuestDB driver: `deadpool_postgres` pools (one per database,
//! created lazily), optional SSH tunnel and rustls TLS.
//!
//! Read layer (layer 2 of the agent read defence):
//! - PostgreSQL / Redshift: every read runs as `BEGIN READ ONLY` -> statements -> `ROLLBACK` on
//!   one pooled connection. The user text is first `prepare`d, which makes the server reject
//!   multi-statement strings, so it cannot `COMMIT` its way out of the read-only transaction.
//!   A connection is returned to the pool only after its `ROLLBACK` succeeded; otherwise (error,
//!   dropped future) it is discarded.
//! - QuestDB (`!supports_transactions`): `BEGIN READ ONLY`, `ROLLBACK`, `SAVEPOINT`,
//!   `DECLARE CURSOR`, `pg_advisory_unlock_all()`, and `pg_catalog` queries are omitted;
//!   `QueryClassifier::classify` enforces single-statement `StatementKind::Read` before any read
//!   hits the wire, and queries run over the simple query protocol.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::{BufMut, BytesMut};
use deadpool_postgres::{ManagerConfig, Object, Pool, RecyclingMethod, Runtime};
use futures_util::StreamExt;
use manta_core::connection::{
    ConnectionConfig, EngineKind, EngineOptions, RedshiftAuthMode, ResolvedSecrets,
};
use manta_core::driver::{
    CellEdit, ColumnInfo, ColumnOrigin, DataModel, DriverAdapter, DriverCapabilities, FailedRow,
    FailedStatement, ForeignKeyInfo, ImportBatchMsg, ImportedRow, IndexInfo, ObjectSchema,
    PG_CTID_COL, PageRequest, QueryResult, ReadBatch, ReadSource, ReferencingKey,
    RoutineDefinition, RoutineInfo, RoutineKind, RowErrorPolicy, RowImportOutcome, RowImportPlan,
    RowImportProgress, RowMutation, SchemaSummary, ScriptRunResult, ScriptStatementOutcome,
    SqlChunk, SqlImportOutcome, SqlImportProgress, SqlStreamMsg, Value, script_sql_preview,
};
use manta_core::engine_spec::HiddenRowId;
use manta_core::{MantaError, Result};
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres::types::{Format, IsNull, ToSql, Type, to_sql_checked};
use tokio_postgres::{Client, NoTls, SimpleQueryMessage};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::cancel::{ExecGuard, Executions};
use crate::sql_util::{
    batch_row_cap, build_batch_insert_sql_in, build_delete_sql_in, build_edit_sql_in,
    build_insert_sql_in, build_page_sql_in, build_select_sql_in, delete_bind_values,
    edit_bind_values, quote_ident, quote_qualified, strip_hidden_row_id,
};
use crate::ssh::{ActiveTunnel, SshTunnelManager};
use crate::tls::build_rustls_config;

const POOL_SIZE: usize = 8;
const CURSOR: &str = "manta_cur";

/// Wire/catalog dialect flavor parameterized within [`PostgresDriver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(feature = "redshift", feature = "questdb")), allow(dead_code))]
pub(crate) enum PostgresFlavor {
    Postgres,
    Redshift,
    QuestDb,
}

impl PostgresFlavor {
    fn from_engine(engine: EngineKind) -> Result<Self> {
        match engine {
            EngineKind::Postgres => Ok(Self::Postgres),
            #[cfg(feature = "redshift")]
            EngineKind::Redshift => Ok(Self::Redshift),
            #[cfg(not(feature = "redshift"))]
            EngineKind::Redshift => Err(MantaError::Unsupported(
                "Redshift driver support is not enabled in this build".into(),
            )),
            #[cfg(feature = "questdb")]
            EngineKind::QuestDb => Ok(Self::QuestDb),
            #[cfg(not(feature = "questdb"))]
            EngineKind::QuestDb => Err(MantaError::Unsupported(
                "QuestDB driver support is not enabled in this build".into(),
            )),
            other => Err(MantaError::Unsupported(format!(
                "PostgresDriver does not handle engine {other:?}"
            ))),
        }
    }

    pub(crate) fn capabilities(self) -> DriverCapabilities {
        match self {
            Self::Postgres => DriverCapabilities {
                data_model: DataModel::Tabular,
                supports_schemas: true,
                supports_transactions: true,
                supports_explain: true,
                supports_cancel: true,
                supports_inline_edit: true,
                supports_pagination: true,
            },
            Self::Redshift => DriverCapabilities {
                data_model: DataModel::Tabular,
                supports_schemas: true,
                supports_transactions: true,
                supports_explain: true,
                supports_cancel: true,
                supports_inline_edit: false,
                supports_pagination: true,
            },
            Self::QuestDb => DriverCapabilities {
                data_model: DataModel::Tabular,
                supports_schemas: false,
                supports_transactions: false,
                supports_explain: true,
                supports_cancel: false,
                supports_inline_edit: false,
                supports_pagination: true,
            },
        }
    }

    fn default_username(self) -> &'static str {
        match self {
            Self::Postgres | Self::Redshift => "postgres",
            Self::QuestDb => "admin",
        }
    }

    fn sets_application_name(self) -> bool {
        match self {
            Self::Postgres => true,
            // Redshift (PG 8.0.2 core) and QuestDB PGWire reject/ignore `application_name` in startup.
            Self::Redshift | Self::QuestDb => false,
        }
    }

    fn supports_savepoints(self) -> bool {
        match self {
            Self::Postgres => true,
            Self::Redshift | Self::QuestDb => false,
        }
    }

    fn enforces_classifier_on_read(self) -> bool {
        match self {
            Self::Postgres => false,
            Self::Redshift | Self::QuestDb => true,
        }
    }

    fn uses_simple_protocol_only(self) -> bool {
        match self {
            Self::Postgres | Self::Redshift => false,
            Self::QuestDb => true,
        }
    }

    fn supports_routines(self) -> bool {
        match self {
            Self::Postgres | Self::Redshift => true,
            Self::QuestDb => false,
        }
    }

    fn supports_views(self) -> bool {
        match self {
            Self::Postgres | Self::Redshift => true,
            Self::QuestDb => false,
        }
    }

    fn supports_foreign_keys(self) -> bool {
        match self {
            Self::Postgres | Self::Redshift => true,
            Self::QuestDb => false,
        }
    }
}

pub(crate) fn read_reset_statements(flavor: PostgresFlavor) -> &'static [&'static str] {
    match flavor {
        PostgresFlavor::Postgres => &["ROLLBACK", "SELECT pg_advisory_unlock_all()"],
        // Redshift has no advisory lock functions (`pg_advisory_unlock_all()` fails).
        PostgresFlavor::Redshift => &["ROLLBACK"],
        // QuestDB has no transactions or advisory locks.
        PostgresFlavor::QuestDb => &[],
    }
}

pub(crate) fn pool_recycling_method(flavor: PostgresFlavor) -> RecyclingMethod {
    match flavor {
        PostgresFlavor::Postgres => RecyclingMethod::Clean,
        // `RecyclingMethod::Clean` runs `pg_advisory_unlock_all()`, `UNLISTEN *`, and `DISCARD`,
        // all of which fail on Redshift and QuestDB.
        PostgresFlavor::Redshift | PostgresFlavor::QuestDb => {
            RecyclingMethod::Custom("SELECT 1".into())
        }
    }
}

/// `now()`/`SYSDATE` is the transaction's start and `statement_timestamp()`/`GETDATE()` this
/// statement's: they differ only while an explicit transaction block is still open. Unlike a
/// `SAVEPOINT` probe it never errors on an idle session, so a successful write leaves nothing in
/// the server log. Returns `None` on non-transactional flavors such as QuestDB.
pub(crate) fn open_transaction_probe_sql(flavor: PostgresFlavor) -> Option<&'static str> {
    match flavor {
        PostgresFlavor::Postgres => Some("SELECT now() <> statement_timestamp()"),
        PostgresFlavor::Redshift => Some("SELECT SYSDATE <> GETDATE()"),
        PostgresFlavor::QuestDb => None,
    }
}

pub(crate) fn list_relations_sql(flavor: PostgresFlavor, has_filter: bool) -> Option<&'static str> {
    match (flavor, has_filter) {
        (PostgresFlavor::Postgres, true) | (PostgresFlavor::Postgres, false) => Some(
            "SELECT c.oid::int8, n.nspname::text, c.relname::text, c.relkind::text \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('r','p','v','m','f') \
               AND n.nspname NOT IN ('pg_catalog','information_schema') \
               AND n.nspname NOT LIKE 'pg\\_toast%' \
               AND ($1::text IS NULL OR c.relname = $1 OR n.nspname || '.' || c.relname = $1) \
             ORDER BY n.nspname, c.relname",
        ),
        (PostgresFlavor::Redshift, false) => Some(
            "SELECT c.oid::int8, n.nspname::text, c.relname::text, c.relkind::text \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('r','v','m','f') \
               AND n.nspname NOT IN ('pg_catalog','pg_internal','information_schema') \
               AND n.nspname NOT LIKE 'pg\\_toast%' \
               AND n.nspname NOT LIKE 'pg\\_temp%' \
             ORDER BY n.nspname, c.relname",
        ),
        (PostgresFlavor::Redshift, true) => Some(
            "SELECT c.oid::int8, n.nspname::text, c.relname::text, c.relkind::text \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind IN ('r','v','m','f') \
               AND n.nspname NOT IN ('pg_catalog','pg_internal','information_schema') \
               AND n.nspname NOT LIKE 'pg\\_toast%' \
               AND n.nspname NOT LIKE 'pg\\_temp%' \
               AND (c.relname = $1 OR n.nspname || '.' || c.relname = $1) \
             ORDER BY n.nspname, c.relname",
        ),
        (PostgresFlavor::QuestDb, _) => None,
    }
}

fn oid_in_list(oids: &[i64]) -> String {
    oids.iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn columns_sql(flavor: PostgresFlavor, oids: &[i64]) -> Option<String> {
    match flavor {
        PostgresFlavor::Postgres => Some(
            "SELECT a.attrelid::int8, a.attname::text, format_type(a.atttypid, a.atttypmod), \
                    NOT a.attnotnull, pg_get_expr(d.adbin, d.adrelid), a.attidentity::text, \
                    a.attgenerated::text, \
                    EXISTS (SELECT 1 FROM pg_index i \
                            WHERE i.indrelid = a.attrelid AND i.indisprimary \
                              AND a.attnum = ANY(i.indkey)), \
                    ARRAY(SELECT e.enumlabel::text \
                          FROM pg_enum e JOIN pg_type t ON t.oid = a.atttypid \
                          WHERE e.enumtypid = CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.oid END \
                          ORDER BY e.enumsortorder) \
             FROM pg_attribute a \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE a.attrelid = ANY($1::int8[]::oid[]) AND a.attnum > 0 AND NOT a.attisdropped \
             ORDER BY a.attrelid, a.attnum"
                .to_string(),
        ),
        PostgresFlavor::Redshift => {
            let in_list = oid_in_list(oids);
            Some(format!(
                "SELECT a.attrelid::int8, a.attname::text, format_type(a.atttypid, a.atttypmod), \
                        NOT a.attnotnull, pg_get_expr(d.adbin, d.adrelid) \
                 FROM pg_attribute a \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE a.attrelid IN ({in_list}) AND a.attnum > 0 AND NOT a.attisdropped \
                 ORDER BY a.attrelid, a.attnum"
            ))
        }
        PostgresFlavor::QuestDb => None,
    }
}

pub(crate) fn list_functions_sql(flavor: PostgresFlavor) -> Option<&'static str> {
    match flavor {
        PostgresFlavor::Postgres => Some(
            "SELECT p.prokind::text, n.nspname::text, p.proname::text, \
                    pg_get_function_identity_arguments(p.oid) \
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE p.prokind IN ('f','p') \
               AND n.nspname NOT IN ('pg_catalog','information_schema') \
               AND n.nspname NOT LIKE 'pg\\_toast%' \
               AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = p.oid \
                               AND d.classid = 'pg_proc'::regclass AND d.deptype = 'e')",
        ),
        PostgresFlavor::Redshift => Some(
            "SELECT CASE WHEN p.prorettype = 0 THEN 'p' ELSE 'f' END, \
                    n.nspname::text, p.proname::text, oidvectortypes(p.proargtypes)::text \
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
             WHERE NOT p.proisagg \
               AND n.nspname NOT IN ('pg_catalog','pg_internal','information_schema') \
               AND n.nspname NOT LIKE 'pg\\_toast%' \
               AND n.nspname NOT LIKE 'pg\\_temp%'",
        ),
        PostgresFlavor::QuestDb => None,
    }
}

pub(crate) fn list_triggers_sql(flavor: PostgresFlavor) -> Option<&'static str> {
    match flavor {
        PostgresFlavor::Postgres => Some(
            "SELECT n.nspname::text, t.tgname::text, n.nspname::text || '.' || c.relname::text \
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE NOT t.tgisinternal \
               AND n.nspname NOT IN ('pg_catalog','information_schema') \
               AND n.nspname NOT LIKE 'pg\\_toast%' \
               AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = t.oid \
                               AND d.classid = 'pg_trigger'::regclass AND d.deptype = 'e') \
               AND NOT (c.relispartition AND EXISTS (SELECT 1 FROM pg_inherits i \
                    JOIN pg_trigger pt ON pt.tgrelid = i.inhparent AND pt.tgname = t.tgname \
                    WHERE i.inhrelid = c.oid))",
        ),
        PostgresFlavor::Redshift | PostgresFlavor::QuestDb => None,
    }
}

pub(crate) fn list_sequences_sql(flavor: PostgresFlavor) -> Option<&'static str> {
    match flavor {
        PostgresFlavor::Postgres => Some(
            "SELECT n.nspname::text, c.relname::text \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relkind = 'S' \
               AND n.nspname NOT IN ('pg_catalog','information_schema') \
               AND n.nspname NOT LIKE 'pg\\_toast%' \
               AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = c.oid \
                               AND d.classid = 'pg_class'::regclass AND d.deptype = 'e')",
        ),
        PostgresFlavor::Redshift | PostgresFlavor::QuestDb => None,
    }
}

pub(crate) fn declare_cursor_sql(flavor: PostgresFlavor, sql: &str) -> Option<String> {
    match flavor {
        PostgresFlavor::Postgres => Some(format!("DECLARE {CURSOR} NO SCROLL CURSOR FOR {sql}")),
        PostgresFlavor::Redshift => {
            if starts_with_query_keyword(sql) || leading_keyword(sql) == "WITH" {
                Some(format!("DECLARE {CURSOR} CURSOR FOR {sql}"))
            } else {
                None
            }
        }
        PostgresFlavor::QuestDb => None,
    }
}

pub(crate) fn close_cursor_sql(flavor: PostgresFlavor) -> Option<String> {
    match flavor {
        PostgresFlavor::Postgres => Some(format!("CLOSE {CURSOR}; RELEASE SAVEPOINT manta_decl")),
        PostgresFlavor::Redshift => Some(format!("CLOSE {CURSOR}")),
        PostgresFlavor::QuestDb => None,
    }
}

pub(crate) fn attach_origins_sql(flavor: PostgresFlavor, oids: &[i64]) -> Option<String> {
    match flavor {
        PostgresFlavor::Postgres => Some(
            "SELECT c.oid::int8, n.nspname::text, c.relname::text, a.attnum, a.attname::text \
             FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 \
             WHERE c.oid::int8 = ANY($1)"
                .to_string(),
        ),
        PostgresFlavor::Redshift => {
            let in_list = oid_in_list(oids);
            Some(format!(
                "SELECT c.oid::int8, n.nspname::text, c.relname::text, a.attnum, a.attname::text \
                 FROM pg_class c \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 \
                 WHERE c.oid::int8 IN ({in_list})"
            ))
        }
        PostgresFlavor::QuestDb => None,
    }
}

/// Quotes a string literal in standard SQL / QuestDB format (`'` -> `''`, strips NUL).
pub(crate) fn quote_pg_literal(s: &str) -> String {
    let sanitized = s.replace('\0', "");
    format!("'{}'", sanitized.replace('\'', "''"))
}

pub(crate) fn questdb_tables_sql(object: Option<&str>) -> String {
    match object {
        Some(name) => format!(
            "SELECT table_name, designatedTimestamp, partitionBy FROM tables() \
             WHERE table_name = {} ORDER BY table_name",
            quote_pg_literal(name)
        ),
        None => "SELECT table_name, designatedTimestamp, partitionBy FROM tables() \
                 ORDER BY table_name"
            .to_string(),
    }
}

pub(crate) fn questdb_table_columns_sql(table_name: &str) -> String {
    format!(
        "SELECT \"column\", type, indexed, designated FROM table_columns({})",
        quote_pg_literal(table_name)
    )
}

fn parse_pg_bool_text(raw: Option<&str>) -> bool {
    raw.is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "t" | "true" | "1"))
}

pub(crate) fn parse_questdb_columns(
    rows: &[(String, String, bool, bool)],
) -> (Vec<ColumnInfo>, Vec<IndexInfo>) {
    let mut columns = Vec::with_capacity(rows.len());
    let mut indexes = Vec::new();
    for (name, data_type, indexed, designated) in rows {
        columns.push(ColumnInfo {
            name: name.clone(),
            data_type: data_type.clone(),
            nullable: !*designated,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        });
        if *indexed {
            indexes.push(IndexInfo {
                name: format!("idx_{name}"),
                columns: vec![name.clone()],
                is_unique: false,
                is_primary: false,
                constraint_name: None,
                is_immutable: true,
                ..Default::default()
            });
        }
    }
    (columns, indexes)
}

pub(crate) fn build_page_sql_for_flavor(
    flavor: PostgresFlavor,
    engine: EngineKind,
    schema: Option<&str>,
    req: &PageRequest,
) -> (String, String) {
    match flavor {
        PostgresFlavor::Postgres | PostgresFlavor::Redshift => {
            build_page_sql_in(engine, schema, req)
        }
        PostgresFlavor::QuestDb => {
            let (select_sql, count_sql) = questdb_select_and_count_sql(engine, req);
            // QuestDB does not support SQL `OFFSET`; pagination uses `LIMIT n` or `LIMIT lo, hi`.
            let page_sql = if req.offset == 0 {
                format!("{select_sql} LIMIT {}", req.limit)
            } else {
                let upper = req.offset.saturating_add(req.limit as u64);
                format!("{select_sql} LIMIT {}, {upper}", req.offset)
            };
            (page_sql, count_sql)
        }
    }
}

fn questdb_select_and_count_sql(engine: EngineKind, req: &PageRequest) -> (String, String) {
    let select_sql = build_select_sql_in(
        engine,
        None,
        &req.object,
        req.filter.as_deref(),
        &req.sort,
    );
    let mut count_sql = format!("SELECT COUNT(*) FROM {}", quote_ident(engine, &req.object));
    if let Some(filter) = req.filter.as_deref().filter(|f| !f.trim().is_empty()) {
        count_sql.push_str(&format!(" WHERE ({filter})"));
    }
    (select_sql, count_sql)
}

fn value_to_questdb_literal(v: &Value) -> Result<String> {
    use std::fmt::Write;
    match v {
        Value::Null => Ok("NULL".into()),
        Value::Bool(b) => Ok(if *b { "true" } else { "false" }.into()),
        Value::Int(i) => Ok(i.to_string()),
        Value::Float(f) => Ok(if f.is_finite() {
            f.to_string()
        } else {
            "NULL".into()
        }),
        Value::Text(s) => {
            if s.contains('\0') {
                return Err(MantaError::QueryRejected(
                    "QuestDB SQL string literal cannot contain NUL bytes".into(),
                ));
            }
            Ok(format!("'{}'", s.replace('\'', "''")))
        }
        Value::Bytes(b) => {
            let mut s = String::with_capacity(b.len() * 2 + 4);
            s.push_str("'\\x");
            for byte in b {
                let _ = write!(s, "{byte:02x}");
            }
            s.push('\'');
            Ok(s)
        }
        Value::Json(j) => {
            let s = j.to_string();
            if s.contains('\0') {
                return Err(MantaError::QueryRejected(
                    "QuestDB JSON string literal cannot contain NUL bytes".into(),
                ));
            }
            Ok(format!("'{}'", s.replace('\'', "''")))
        }
    }
}

pub(crate) fn build_questdb_batch_insert_sql(
    table: &str,
    columns: &[String],
    rows: &[&[Value]],
) -> Result<String> {
    if columns.is_empty() {
        return Err(MantaError::QueryRejected(
            "batch insert requires at least one column".into(),
        ));
    }
    if rows.is_empty() {
        return Err(MantaError::QueryRejected(
            "batch insert requires at least one row".into(),
        ));
    }
    let target = quote_ident(EngineKind::QuestDb, table);
    let cols: Vec<String> = columns
        .iter()
        .map(|c| quote_ident(EngineKind::QuestDb, c))
        .collect();
    let mut sql = format!("INSERT INTO {target} ({}) VALUES ", cols.join(", "));
    for (r_idx, row) in rows.iter().enumerate() {
        if r_idx > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        for c_idx in 0..columns.len() {
            if c_idx > 0 {
                sql.push_str(", ");
            }
            let val = row.get(c_idx).unwrap_or(&Value::Null);
            sql.push_str(&value_to_questdb_literal(val)?);
        }
        sql.push(')');
    }
    Ok(sql)
}

pub(crate) fn validate_read_query(
    flavor: PostgresFlavor,
    engine: EngineKind,
    query: &str,
) -> Result<()> {
    if flavor.enforces_classifier_on_read() {
        let classification = manta_core::classifier::QueryClassifier::classify(engine, query);
        if classification.kind != manta_core::classifier::StatementKind::Read
            || classification.statement_count != 1
        {
            return Err(MantaError::QueryRejected(
                "read-only execution rejected a non-read or multi-statement query".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn should_resolve_redshift_iam(
    flavor: PostgresFlavor,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
) -> bool {
    match flavor {
        PostgresFlavor::Postgres | PostgresFlavor::QuestDb => false,
        PostgresFlavor::Redshift => {
            let password_empty = secrets.password.as_deref().is_none_or(str::is_empty);
            match cfg.engine_options.as_ref() {
                Some(EngineOptions::Redshift {
                    auth_mode,
                    cluster_id,
                    workgroup,
                    ..
                }) => {
                    let has_cluster = cluster_id.as_deref().is_some_and(|s| !s.trim().is_empty());
                    let has_workgroup = workgroup.as_deref().is_some_and(|s| !s.trim().is_empty());
                    *auth_mode == RedshiftAuthMode::AwsIam
                        || ((has_cluster || has_workgroup) && password_empty)
                        || (cfg.aws_iam.is_some() && password_empty)
                }
                None
                | Some(
                    EngineOptions::ClickHouse { .. }
                    | EngineOptions::TrinoPresto { .. }
                    | EngineOptions::Druid { .. }
                    | EngineOptions::Pinot { .. }
                    | EngineOptions::Snowflake { .. }
                    | EngineOptions::BigQuery { .. }
                    | EngineOptions::Databricks { .. }
                    | EngineOptions::Athena { .. }
                    | EngineOptions::MongoDb { .. }
                    | EngineOptions::Redis { .. },
                ) => cfg.aws_iam.is_some() && password_empty,
            }
        }
    }
}

/// Reads the probe's single boolean cell (`t` = a transaction is still open).
fn probe_says_open(cell: Option<&str>) -> Result<bool> {
    match cell {
        Some("t") => Ok(true),
        Some("f") => Ok(false),
        other => Err(MantaError::Driver(format!(
            "unexpected transaction probe result: {other:?}"
        ))),
    }
}

/// Returns the first ASCII keyword of `sql` (uppercased), skipping leading whitespace and comments.
fn leading_keyword(sql: &str) -> String {
    let mut s = sql.trim_start();
    loop {
        if let Some(rest) = s.strip_prefix("--") {
            s = rest.split_once('\n').map_or("", |(_, tail)| tail).trim_start();
        } else if let Some(rest) = s.strip_prefix("/*") {
            let mut depth = 1usize;
            let bytes = rest.as_bytes();
            let mut i = 0;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            s = rest[i..].trim_start();
        } else {
            break;
        }
    }
    s.chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase()
}

/// Returns true if the first SQL keyword is a DML command whose `CommandComplete` count
/// represents rows modified even when `RETURNING` emits rows.
fn starts_with_dml_keyword(sql: &str) -> bool {
    matches!(
        leading_keyword(sql).as_str(),
        "INSERT" | "UPDATE" | "DELETE" | "MERGE"
    )
}

/// Returns true if the statement starts with a query keyword eligible for server-side
/// cursor-bounded fetching (`DECLARE CURSOR` + `FETCH FORWARD`).
fn starts_with_query_keyword(sql: &str) -> bool {
    matches!(leading_keyword(sql).as_str(), "SELECT" | "VALUES" | "TABLE")
}

fn pg_err(e: tokio_postgres::Error) -> MantaError {
    if let Some(db) = e.as_db_error() {
        let msg = format!("{} ({}): {}", db.severity(), db.code().code(), db.message());
        return if db.code().code().starts_with("28") {
            MantaError::Auth(msg)
        } else {
            MantaError::Driver(msg)
        };
    }
    let mut msg = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    MantaError::Driver(msg)
}

fn connect_err(e: impl std::fmt::Display) -> MantaError {
    MantaError::Connection(e.to_string())
}

/// Splits `schema.table` at the first dot; a bare name has no schema.
fn split_object(object: &str) -> (Option<&str>, &str) {
    match object.split_once('.') {
        Some((s, n)) if !s.is_empty() && !n.is_empty() => (Some(s), n),
        _ => (None, object),
    }
}

/// Sends every value in PostgreSQL text format so the server parses it per the target
/// column type (numeric, uuid, timestamps, ... need no client-side type knowledge).
#[derive(Debug)]
struct PgText<'a>(&'a Value);

impl ToSql for PgText<'_> {
    fn to_sql(
        &self,
        _ty: &Type,
        out: &mut BytesMut,
    ) -> std::result::Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        let text = match self.0 {
            Value::Null => return Ok(IsNull::Yes),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Float(f) => f.to_string(),
            Value::Text(s) => s.clone(),
            Value::Bytes(b) => {
                let mut s = String::from("\\x");
                for byte in b {
                    s.push_str(&format!("{byte:02x}"));
                }
                s
            }
            Value::Json(j) => j.to_string(),
        };
        out.put_slice(text.as_bytes());
        Ok(IsNull::No)
    }

    fn accepts(_ty: &Type) -> bool {
        true
    }

    fn encode_format(&self, _ty: &Type) -> Format {
        Format::Text
    }

    to_sql_checked!();
}

/// Converts a text-format cell to a typed `Value` using the column's type.
fn from_text(ty: &Type, text: Option<&str>) -> Value {
    let Some(t) = text else {
        return Value::Null;
    };
    let parsed = if *ty == Type::BOOL {
        match t.trim().to_ascii_lowercase().as_str() {
            "t" | "true" => Some(Value::Bool(true)),
            "f" | "false" => Some(Value::Bool(false)),
            _ => None,
        }
    } else if *ty == Type::INT2 || *ty == Type::INT4 || *ty == Type::INT8 || *ty == Type::OID {
        t.parse().ok().map(Value::Int)
    } else if *ty == Type::FLOAT4 || *ty == Type::FLOAT8 {
        t.parse().ok().map(Value::Float)
    } else if *ty == Type::JSON || *ty == Type::JSONB {
        serde_json::from_str(t).ok().map(Value::Json)
    } else if *ty == Type::BYTEA {
        decode_bytea_hex(t).map(Value::Bytes)
    } else {
        None
    };
    parsed.unwrap_or_else(|| Value::Text(t.to_string()))
}

fn decode_bytea_hex(t: &str) -> Option<Vec<u8>> {
    let hex = t.strip_prefix("\\x")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

/// A pooled connection that is discarded (not recycled) unless marked clean again.
struct Conn {
    obj: Option<Object>,
    dirty: bool,
    flavor: PostgresFlavor,
}

impl Conn {
    fn client(&self) -> &Client {
        self.obj.as_ref().expect("connection present until drop")
    }

    /// After a read: ends the transaction and drops session-level advisory locks (on Postgres;
    /// skipped on Redshift). The connection goes back to the pool only if that succeeded and
    /// the statement was a plain row query; anything that ran through the simple-protocol
    /// fallback (EXPLAIN, `PREPARE`, ...) might have changed session state, so it is discarded.
    async fn reset_read(&mut self, plain: bool) -> Result<()> {
        let client = self.client();
        for sql in read_reset_statements(self.flavor) {
            client.simple_query(sql).await.map_err(pg_err)?;
        }
        self.dirty = !plain;
        Ok(())
    }

    /// Ends any open transaction; on success the connection may go back to the pool.
    async fn rollback(&mut self) -> Result<()> {
        if !self.flavor.capabilities().supports_transactions {
            return Ok(());
        }
        self.client()
            .simple_query("ROLLBACK")
            .await
            .map_err(pg_err)?;
        self.dirty = false;
        Ok(())
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if self.dirty
            && let Some(obj) = self.obj.take()
        {
            // Closes the connection instead of returning it to the pool.
            drop(Object::take(obj));
        }
    }
}

#[derive(Clone)]
enum Tls {
    None,
    Rustls(MakeRustlsConnect),
}

pub struct PostgresDriver {
    engine: EngineKind,
    flavor: PostgresFlavor,
    base: tokio_postgres::Config,
    tls: Tls,
    default_db: String,
    pools: Mutex<HashMap<String, Pool>>,
    execs: Arc<Executions>,
    /// Where a cancel request connects: `(tls server name, connect host, connect port)`.
    cancel_target: (String, String, u16),
    tunnel: Mutex<Option<ActiveTunnel>>,
    closed: std::sync::atomic::AtomicBool,
}

impl PostgresDriver {
    /// Opens the SSH tunnel (when configured), builds the pool for the default database and
    /// verifies it with a `SELECT 1`.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let flavor = PostgresFlavor::from_engine(cfg.engine)?;
        let host = cfg
            .host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| cfg.engine.spec().default_host.map(str::to_string))
            .unwrap_or_else(|| "localhost".into());
        let port = cfg.port.or(cfg.engine.spec().default_port).unwrap_or(5432);
        let mut base = tokio_postgres::Config::new();

        if should_resolve_redshift_iam(flavor, cfg, secrets) {
            let (iam_user, iam_pw) =
                crate::cloud_auth::resolve_redshift_iam_credentials(cfg, secrets).await?;
            base.user(&iam_user);
            base.password(&iam_pw);
        } else {
            base.user(
                cfg.username
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| flavor.default_username()),
            );
            if let Some(pw) = &secrets.password {
                base.password(pw);
            }
        }
        base.connect_timeout(Duration::from_secs(15));
        if flavor.sets_application_name() {
            base.application_name("manta");
        }

        let mut cancel_target = (host.clone(), host.clone(), port);
        let tunnel = match ssh.open_for_connection(cfg, secrets, &host, port).await? {
            Some(t) => {
                // Connect through the tunnel but keep `host` for TLS name verification.
                base.host(&host)
                    .hostaddr(std::net::IpAddr::from([127, 0, 0, 1]))
                    .port(t.local_port());
                cancel_target.1 = "127.0.0.1".into();
                cancel_target.2 = t.local_port();
                Some(t)
            }
            None => {
                base.host(&host).port(port);
                None
            }
        };
        let tls = if cfg.tls.enabled {
            let rustls = build_rustls_config(&cfg.tls, secrets.tls_client_key_pem.as_deref())?;
            base.ssl_mode(tokio_postgres::config::SslMode::Require);
            Tls::Rustls(MakeRustlsConnect::new(rustls))
        } else {
            Tls::None
        };
        let default_db = cfg
            .default_database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| cfg.engine.implicit_default_database().map(str::to_string))
            .unwrap_or_else(|| "postgres".into());
        let driver = Self {
            engine: cfg.engine,
            flavor,
            base,
            tls,
            default_db,
            pools: Mutex::new(HashMap::new()),
            execs: Arc::default(),
            cancel_target,
            tunnel: Mutex::new(tunnel),
            closed: false.into(),
        };
        let conn = driver.acquire("").await?;
        conn.client()
            .simple_query("SELECT 1")
            .await
            .map_err(|e| MantaError::Connection(format!("connection check failed: {e}")))?;
        Ok(driver)
    }

    /// Number of server-side cancels launched by dropped futures (test hook).
    #[doc(hidden)]
    pub fn cancels_fired(&self) -> u64 {
        self.execs.cancels_fired()
    }

    fn pool(&self, database: &str) -> Result<Pool> {
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(MantaError::Connection("connection is closed".into()));
        }
        let db = if database.is_empty() {
            self.default_db.as_str()
        } else {
            database
        };
        let mut pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pools.get(db) {
            return Ok(p.clone());
        }
        let mut cfg = self.base.clone();
        cfg.dbname(db);
        let mgr_cfg = ManagerConfig {
            recycling_method: pool_recycling_method(self.flavor),
        };
        let mgr = match &self.tls {
            Tls::None => deadpool_postgres::Manager::from_config(cfg, NoTls, mgr_cfg),
            Tls::Rustls(t) => deadpool_postgres::Manager::from_config(cfg, t.clone(), mgr_cfg),
        };
        let pool = Pool::builder(mgr)
            .max_size(POOL_SIZE)
            .runtime(Runtime::Tokio1)
            .wait_timeout(Some(Duration::from_secs(30)))
            .create_timeout(Some(Duration::from_secs(15)))
            .build()
            .map_err(connect_err)?;
        pools.insert(db.to_string(), pool.clone());
        Ok(pool)
    }

    async fn acquire(&self, database: &str) -> Result<Conn> {
        let obj = self.pool(database)?.get().await.map_err(|e| match e {
            deadpool_postgres::PoolError::Backend(e) => match pg_err(e) {
                MantaError::Driver(m) => MantaError::Connection(m),
                other => other,
            },
            other => MantaError::Connection(other.to_string()),
        })?;
        Ok(Conn {
            obj: Some(obj),
            dirty: false,
            flavor: self.flavor,
        })
    }

    /// Fetches the backend pid (optionally after `prefix`, in the same round trip) and
    /// registers this execution; dropping the guard before `finish` cancels it server-side.
    /// Returns `Ok(None)` when `supports_cancel` is `false` (QuestDB).
    async fn track(&self, conn: &Conn, prefix: Option<&str>) -> Result<Option<ExecGuard>> {
        if !self.flavor.capabilities().supports_cancel {
            if let Some(p) = prefix {
                conn.client().simple_query(p).await.map_err(pg_err)?;
            }
            return Ok(None);
        }
        let sql = match prefix {
            Some(p) => format!("{p}; SELECT pg_backend_pid()"),
            None => "SELECT pg_backend_pid()".to_string(),
        };
        let msgs = conn.client().simple_query(&sql).await.map_err(pg_err)?;
        let pid = msgs
            .iter()
            .find_map(|m| match m {
                SimpleQueryMessage::Row(r) => r.get(0).map(str::to_string),
                _ => None,
            })
            .ok_or_else(|| MantaError::Driver("no backend pid returned".into()))?;
        let token = conn.client().cancel_token();
        let tls = self.tls.clone();
        let (server_name, host, port) = self.cancel_target.clone();
        Ok(Some(ExecGuard::begin(
            &self.execs,
            pid,
            move |reg, key, seq| {
                Box::pin(async move {
                    // Open the side channel first, then re-check the execution is still current.
                    if let Ok(stream) = tokio::net::TcpStream::connect((host.as_str(), port)).await
                        && reg.is_current(&key, seq)
                    {
                        let _ = match tls {
                            Tls::None => token.cancel_query_raw(stream, NoTls).await,
                            Tls::Rustls(mut t) => {
                                match MakeTlsConnect::<tokio::net::TcpStream>::make_tls_connect(
                                    &mut t,
                                    &server_name,
                                ) {
                                    Ok(c) => token.cancel_query_raw(stream, c).await,
                                    Err(_) => Ok(()),
                                }
                            }
                        };
                    }
                    reg.end(&key, seq);
                })
            },
        )))
    }

    /// Runs `queries` (each with an optional row limit) inside one read-only wrapper.
    /// Callers must validate user-supplied SQL/filters via `validate_read_query` first.
    async fn read_only(
        &self,
        database: &str,
        queries: &[(String, Option<usize>)],
        with_origin: bool,
    ) -> Result<Vec<QueryResult>> {
        let mut conn = self.acquire(database).await?;
        conn.dirty = true;
        let prefix = self
            .flavor
            .capabilities()
            .supports_transactions
            .then_some("BEGIN READ ONLY");
        let mut exec = self.track(&conn, prefix).await?;
        let mut out = Vec::new();
        let mut failure = None;
        let mut plain = true;
        for (sql, limit) in queries {
            match run_query(conn.client(), self.flavor, sql, *limit, with_origin, &mut plain).await
            {
                Ok(r) => out.push(r),
                Err(e) => {
                    if self.flavor.uses_simple_protocol_only() {
                        plain = false;
                    }
                    failure = Some(e);
                    break;
                }
            }
        }
        finish_exec(&mut exec);
        let rolled_back = conn.reset_read(plain).await;
        if let Some(e) = failure {
            return Err(e);
        }
        rolled_back?;
        Ok(out)
    }
}

fn finish_exec(exec: &mut Option<ExecGuard>) {
    if let Some(guard) = exec.as_mut() {
        guard.finish();
    }
}

fn simple_columns_to_info(cols: &[tokio_postgres::SimpleColumn]) -> Vec<ColumnInfo> {
    cols.iter()
        .map(|c| ColumnInfo {
            name: c.name().to_string(),
            data_type: String::new(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        })
        .collect()
}

fn questdb_row_values(
    types: &[Type],
    col_count: usize,
    row: &tokio_postgres::SimpleQueryRow,
) -> Vec<Value> {
    if types.len() == col_count && !types.is_empty() {
        row_values(types, row)
    } else {
        (0..col_count)
            .map(|i| row.get(i).map_or(Value::Null, |s| Value::Text(s.to_string())))
            .collect()
    }
}

/// Runs one read statement on QuestDB using simple query protocol without `BEGIN READ ONLY` or
/// cursors. Performs best-effort `prepare` for column type metadata, falling back safely to text
/// decoding on unsupported commands (`SHOW`, `EXPLAIN`) or unknown PG OIDs.
async fn run_questdb_query(
    client: &Client,
    sql: &str,
    limit: Option<usize>,
    plain: &mut bool,
) -> Result<QueryResult> {
    let start = Instant::now();
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let prepared = client.prepare(sql).await.ok().map(|s| describe(&s));
    let (types, mut columns) = match prepared {
        Some((t, c)) => (t, c),
        None => (Vec::new(), Vec::new()),
    };
    let mut rows = Vec::new();
    let mut truncated = false;
    let stream = match client.simple_query_raw(sql).await {
        Ok(s) => s,
        Err(e) => {
            *plain = false;
            return Err(pg_err(e));
        }
    };
    let mut stream = std::pin::pin!(stream);
    while let Some(msg) = stream.next().await {
        let msg = match msg {
            Ok(m) => m,
            Err(e) => {
                *plain = false;
                return Err(pg_err(e));
            }
        };
        match msg {
            SimpleQueryMessage::RowDescription(cols) => {
                if columns.is_empty() {
                    columns = simple_columns_to_info(cols.as_ref());
                }
            }
            SimpleQueryMessage::Row(r) => {
                if columns.is_empty() {
                    columns = simple_columns_to_info(r.columns());
                }
                if limit.is_some_and(|l| rows.len() >= l) {
                    truncated = true;
                    *plain = false;
                    break;
                }
                rows.push(questdb_row_values(&types, columns.len(), &r));
            }
            SimpleQueryMessage::CommandComplete(_) => {}
            _ => {}
        }
    }
    Ok(QueryResult {
        columns,
        rows,
        rows_affected: 0,
        execution_time_ms: start.elapsed().as_millis() as u64,
        truncated,
        total_count: None,
        row_ids: Vec::new(),
    })
}

/// Streams one QuestDB statement in `batch`-sized chunks over `simple_query_raw` without
/// `BEGIN READ ONLY` or `DECLARE CURSOR`. Marks `*plain = false` if the receiver drops early so
/// the connection is discarded rather than returning unread packets to the pool.
async fn run_questdb_stream(
    client: &Client,
    sql: &str,
    batch: usize,
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
    plain: &mut bool,
) -> Result<u64> {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let prepared = client.prepare(sql).await.ok().map(|s| describe(&s));
    let (types, prepared_cols) = match prepared {
        Some((t, c)) => (t, Some(c)),
        None => (Vec::new(), None),
    };
    let stream = match client.simple_query_raw(sql).await {
        Ok(s) => s,
        Err(e) => {
            *plain = false;
            return Err(pg_err(e));
        }
    };
    let mut stream = std::pin::pin!(stream);
    let mut sent = 0u64;
    let mut sent_columns = false;
    let mut col_count = 0usize;
    let mut rows = Vec::with_capacity(batch);

    while let Some(msg) = stream.next().await {
        let msg = match msg {
            Ok(m) => m,
            Err(e) => {
                *plain = false;
                return Err(pg_err(e));
            }
        };
        match msg {
            SimpleQueryMessage::RowDescription(cols) => {
                if !sent_columns {
                    let columns = prepared_cols
                        .as_ref()
                        .filter(|c| c.len() == cols.len())
                        .cloned()
                        .unwrap_or_else(|| simple_columns_to_info(cols.as_ref()));
                    col_count = columns.len();
                    sent_columns = true;
                    if tx.send(ReadBatch::Columns(columns)).await.is_err() {
                        *plain = false;
                        return Ok(sent);
                    }
                }
            }
            SimpleQueryMessage::Row(r) => {
                if !sent_columns {
                    let columns = prepared_cols
                        .as_ref()
                        .filter(|c| c.len() == r.columns().len())
                        .cloned()
                        .unwrap_or_else(|| simple_columns_to_info(r.columns()));
                    col_count = columns.len();
                    sent_columns = true;
                    if tx.send(ReadBatch::Columns(columns)).await.is_err() {
                        *plain = false;
                        return Ok(sent);
                    }
                }
                rows.push(questdb_row_values(&types, col_count, &r));
                if rows.len() == batch {
                    let n = rows.len() as u64;
                    let full = std::mem::replace(&mut rows, Vec::with_capacity(batch));
                    if tx.send(ReadBatch::Rows(full)).await.is_err() {
                        *plain = false;
                        return Ok(sent);
                    }
                    sent += n;
                }
            }
            SimpleQueryMessage::CommandComplete(_) => {}
            _ => {}
        }
    }

    if !sent_columns {
        let columns = prepared_cols.unwrap_or_default();
        if tx.send(ReadBatch::Columns(columns)).await.is_err() {
            return Ok(sent);
        }
    }
    if !rows.is_empty() {
        let n = rows.len() as u64;
        if tx.send(ReadBatch::Rows(rows)).await.is_ok() {
            sent += n;
        }
    }
    Ok(sent)
}

/// Runs one statement on a connection already inside a read-only transaction.
///
/// `prepare` first: the server refuses multi-statement text there, so the same text can
/// safely be sent through the simple protocol (which yields text values for every type).
/// Statements with result columns go through a cursor so a limit bounds what is fetched; if
/// the cursor cannot be declared (EXPLAIN, SHOW, ...) or there are no columns, the statement
/// runs via the simple protocol and `*plain` is cleared (the caller then discards the
/// connection).
async fn run_query(
    client: &Client,
    flavor: PostgresFlavor,
    sql: &str,
    limit: Option<usize>,
    with_origin: bool,
    plain: &mut bool,
) -> Result<QueryResult> {
    if flavor.uses_simple_protocol_only() {
        return run_questdb_query(client, sql, limit, plain).await;
    }
    let start = Instant::now();
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let stmt = client.prepare(sql).await.map_err(pg_err)?;
    let (types, mut columns) = describe(&stmt);
    if with_origin {
        attach_origins(client, flavor, &stmt, &mut columns).await?;
    }
    let mut msgs = None;
    if !types.is_empty() && declare_cursor_for_read(client, flavor, sql, true).await? {
        let fetch = match limit {
            Some(l) => format!("FETCH FORWARD {} FROM {CURSOR}", l.saturating_add(1)),
            None => format!("FETCH ALL FROM {CURSOR}"),
        };
        let fetched = client.simple_query(&fetch).await.map_err(pg_err)?;
        close_cursor(client, flavor).await?;
        msgs = Some(fetched);
    }
    let msgs = match msgs {
        Some(m) => m,
        None => {
            *plain = false;
            client.simple_query(sql).await.map_err(pg_err)?
        }
    };
    let mut rows = Vec::new();
    for m in &msgs {
        if let SimpleQueryMessage::Row(r) = m {
            rows.push(row_values(&types, r));
        }
    }
    let truncated = limit.is_some_and(|l| rows.len() > l);
    if let Some(l) = limit {
        rows.truncate(l);
    }
    Ok(QueryResult {
        columns,
        rows,
        rows_affected: 0,
        execution_time_ms: start.elapsed().as_millis() as u64,
        truncated,
        total_count: None,
        row_ids: Vec::new(),
    })
}

/// Declares the read cursor. On Postgres uses `SAVEPOINT` + `NO SCROLL`; on Redshift (which
/// has neither savepoints nor `NO SCROLL`) skips non-query statements up front and recovers
/// from a rejected cursor by restarting `BEGIN READ ONLY`.
async fn declare_cursor_for_read(
    client: &Client,
    flavor: PostgresFlavor,
    sql: &str,
    in_read_only_tx: bool,
) -> Result<bool> {
    let Some(decl_sql) = declare_cursor_sql(flavor, sql) else {
        return Ok(false);
    };
    match flavor {
        PostgresFlavor::Postgres => {
            client
                .simple_query("SAVEPOINT manta_decl")
                .await
                .map_err(pg_err)?;
            match client.execute(&decl_sql, &[]).await {
                Ok(_) => Ok(true),
                Err(_) => {
                    client
                        .simple_query("ROLLBACK TO SAVEPOINT manta_decl")
                        .await
                        .map_err(pg_err)?;
                    Ok(false)
                }
            }
        }
        PostgresFlavor::Redshift => match client.execute(&decl_sql, &[]).await {
            Ok(_) => Ok(true),
            Err(e) => {
                if !in_read_only_tx {
                    return Err(pg_err(e));
                }
                client.simple_query("ROLLBACK").await.map_err(pg_err)?;
                client
                    .simple_query("BEGIN READ ONLY")
                    .await
                    .map_err(pg_err)?;
                Ok(false)
            }
        },
        PostgresFlavor::QuestDb => Ok(false),
    }
}

/// Closes the cursor from [`declare_cursor_for_read`] (and releases its savepoint on Postgres).
async fn close_cursor(client: &Client, flavor: PostgresFlavor) -> Result<()> {
    let Some(sql) = close_cursor_sql(flavor) else {
        return Ok(());
    };
    client.simple_query(&sql).await.map_err(pg_err)?;
    Ok(())
}

/// Resolves base-table origins for `stmt`'s columns via one catalog lookup.
async fn attach_origins(
    client: &Client,
    flavor: PostgresFlavor,
    stmt: &tokio_postgres::Statement,
    columns: &mut [ColumnInfo],
) -> Result<()> {
    let mut oids: Vec<i64> = stmt
        .columns()
        .iter()
        .filter_map(|c| c.table_oid().filter(|&o| o != 0).map(i64::from))
        .collect();
    oids.sort_unstable();
    oids.dedup();
    if oids.is_empty() {
        return Ok(());
    }
    let Some(sql) = attach_origins_sql(flavor, &oids) else {
        return Ok(());
    };
    let rows = match flavor {
        PostgresFlavor::Postgres => client.query(&sql, &[&oids]).await.map_err(pg_err)?,
        PostgresFlavor::Redshift => client.query(&sql, &[]).await.map_err(pg_err)?,
        PostgresFlavor::QuestDb => return Ok(()),
    };
    let mut map: HashMap<(i64, i16), (String, String)> = HashMap::with_capacity(rows.len());
    for r in &rows {
        let oid: i64 = r.get(0);
        let schema: String = r.get(1);
        let table: String = r.get(2);
        let attnum: i16 = r.get(3);
        let col: String = r.get(4);
        map.insert((oid, attnum), (format!("{schema}.{table}"), col));
    }
    for (sc, info) in stmt.columns().iter().zip(columns.iter_mut()) {
        if let (Some(oid), Some(attnum)) = (sc.table_oid(), sc.column_id())
            && oid != 0
            && attnum > 0
            && let Some((table, column)) = map.get(&(i64::from(oid), attnum))
        {
            info.origin = Some(ColumnOrigin {
                database: None,
                table: table.clone(),
                column: column.clone(),
            });
        }
    }
    Ok(())
}

/// Column types and `ColumnInfo`s of a prepared statement.
fn describe(stmt: &tokio_postgres::Statement) -> (Vec<Type>, Vec<ColumnInfo>) {
    let types = stmt.columns().iter().map(|c| c.type_().clone()).collect();
    let columns = stmt
        .columns()
        .iter()
        .map(|c| ColumnInfo {
            name: c.name().to_string(),
            data_type: c.type_().name().to_string(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        })
        .collect();
    (types, columns)
}

/// Converts one simple-protocol row to typed values.
fn row_values(types: &[Type], row: &tokio_postgres::SimpleQueryRow) -> Vec<Value> {
    types
        .iter()
        .enumerate()
        .map(|(i, ty)| from_text(ty, row.get(i)))
        .collect()
}

/// Sends `rows` in chunks of `batch`; returns `None` once the receiver is gone.
async fn send_chunks(
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
    types: &[Type],
    msgs: &[SimpleQueryMessage],
    batch: usize,
    sent: &mut u64,
) -> Option<()> {
    let mut rows = Vec::with_capacity(batch);
    for m in msgs {
        if let SimpleQueryMessage::Row(r) = m {
            rows.push(row_values(types, r));
            if rows.len() == batch {
                let n = rows.len() as u64;
                let full = std::mem::replace(&mut rows, Vec::with_capacity(batch));
                tx.send(ReadBatch::Rows(full)).await.ok()?;
                *sent += n;
            }
        }
    }
    if !rows.is_empty() {
        let n = rows.len() as u64;
        tx.send(ReadBatch::Rows(rows)).await.ok()?;
        *sent += n;
    }
    Some(())
}

/// Streams one statement on a connection already inside a read-only transaction: the
/// columns first, then rows fetched `batch` at a time from a cursor. Without a cursor
/// (EXPLAIN, SHOW, ...) the statement runs once and `*plain` is cleared. Returns the rows
/// sent; a vanished receiver ends the stream early with `Ok`.
async fn run_stream(
    client: &Client,
    flavor: PostgresFlavor,
    sql: &str,
    batch: usize,
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
    plain: &mut bool,
) -> Result<u64> {
    if flavor.uses_simple_protocol_only() {
        return run_questdb_stream(client, sql, batch, tx, plain).await;
    }
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let stmt = client.prepare(sql).await.map_err(pg_err)?;
    let (types, columns) = describe(&stmt);
    if tx.send(ReadBatch::Columns(columns)).await.is_err() {
        return Ok(0);
    }
    let mut sent = 0u64;
    let mut declared = false;
    if !types.is_empty() {
        declared = declare_cursor_for_read(client, flavor, sql, true).await?;
    }
    if declared {
        let fetch = format!("FETCH FORWARD {batch} FROM {CURSOR}");
        loop {
            let msgs = client.simple_query(&fetch).await.map_err(pg_err)?;
            let before = sent;
            if send_chunks(tx, &types, &msgs, batch, &mut sent)
                .await
                .is_none()
                || sent == before
            {
                break;
            }
        }
        close_cursor(client, flavor).await?;
    } else {
        *plain = false;
        let msgs = client.simple_query(sql).await.map_err(pg_err)?;
        // Ignored: a vanished receiver just ends the stream.
        let _ = send_chunks(tx, &types, &msgs, batch, &mut sent).await;
    }
    Ok(sent)
}

/// `pg_trigger.tgtype` bits to (timing, events, level).
fn decode_tgtype(tgtype: i16) -> (&'static str, String, &'static str) {
    let timing = if tgtype & 64 != 0 {
        "INSTEAD OF"
    } else if tgtype & 2 != 0 {
        "BEFORE"
    } else {
        "AFTER"
    };
    let events = [
        (4, "INSERT"),
        (16, "UPDATE"),
        (8, "DELETE"),
        (32, "TRUNCATE"),
    ]
    .iter()
    .filter(|(bit, _)| tgtype & bit != 0)
    .map(|(_, n)| *n)
    .collect::<Vec<_>>()
    .join(" OR ");
    (
        timing,
        events,
        if tgtype & 1 != 0 { "ROW" } else { "STATEMENT" },
    )
}

/// Rebuilds a `CREATE SEQUENCE` statement from `pg_sequences` columns.
#[allow(clippy::too_many_arguments)]
fn compose_sequence_ddl(
    schema: &str,
    name: &str,
    data_type: &str,
    start: i64,
    increment: i64,
    min: i64,
    max: i64,
    cycle: bool,
) -> String {
    format!(
        "CREATE SEQUENCE {} AS {data_type} INCREMENT BY {increment} MINVALUE {min} \
         MAXVALUE {max} START WITH {start} {};",
        quote_qualified(EngineKind::Postgres, Some(schema), name),
        if cycle { "CYCLE" } else { "NO CYCLE" }
    )
}

fn kind_label(relkind: &str) -> &'static str {
    match relkind {
        "v" => "view",
        "m" => "materialized view",
        "f" => "foreign table",
        _ => "table",
    }
}

fn pg_fk_action(code: &str) -> Option<String> {
    match code {
        "a" => Some("NO ACTION".into()),
        "r" => Some("RESTRICT".into()),
        "c" => Some("CASCADE".into()),
        "n" => Some("SET NULL".into()),
        "d" => Some("SET DEFAULT".into()),
        _ => None,
    }
}

/// Introspects every relation in `rels` (`oid, schema, name, kind`) with a fixed number of
/// catalog queries, pipelined on one connection, instead of several round trips per relation.
async fn objects_schema(
    client: &Client,
    flavor: PostgresFlavor,
    rels: Vec<(i64, String, String, String)>,
) -> Result<Vec<ObjectSchema>> {
    if rels.is_empty() {
        return Ok(Vec::new());
    }
    match flavor {
        PostgresFlavor::Postgres => pg_objects_schema(client, rels).await,
        PostgresFlavor::Redshift => redshift_objects_schema(client, rels).await,
        PostgresFlavor::QuestDb => Ok(Vec::new()),
    }
}

async fn pg_objects_schema(
    client: &Client,
    rels: Vec<(i64, String, String, String)>,
) -> Result<Vec<ObjectSchema>> {
    let oids: Vec<i64> = rels.iter().map(|r| r.0).collect();
    let params: &[&(dyn ToSql + Sync)] = &[&oids];
    let col_query = columns_sql(PostgresFlavor::Postgres, &oids)
        .ok_or_else(|| MantaError::Driver("missing Postgres columns query".into()))?;
    let (columns, indexes, foreign_keys) = tokio::try_join!(
        client.query(&col_query, params),
        client.query(
            "SELECT i.indrelid::int8, ic.relname::text, i.indisunique, i.indisprimary, \
                    ARRAY(SELECT a.attname::text \
                          FROM unnest(i.indkey::int2[]) WITH ORDINALITY k(attnum, ord) \
                          JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum \
                          ORDER BY k.ord), \
                    con.conname::text, con.contype::text \
             FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid \
             LEFT JOIN pg_constraint con ON con.conindid = i.indexrelid AND con.contype IN ('u', 'x') \
             WHERE i.indrelid = ANY($1::int8[]::oid[]) ORDER BY i.indrelid, ic.relname",
            params,
        ),
        client.query(
            "SELECT con.conrelid::int8, con.conname::text, \
                    ARRAY(SELECT a.attname::text \
                          FROM unnest(con.conkey) WITH ORDINALITY k(attnum, ord) \
                          JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum \
                          ORDER BY k.ord), \
                    format('%s.%s', fn.nspname, fc.relname), \
                    ARRAY(SELECT a.attname::text \
                          FROM unnest(con.confkey) WITH ORDINALITY k(attnum, ord) \
                          JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.attnum \
                          ORDER BY k.ord), \
                    con.confdeltype::text, con.confupdtype::text \
             FROM pg_constraint con \
             JOIN pg_class fc ON fc.oid = con.confrelid \
             JOIN pg_namespace fn ON fn.oid = fc.relnamespace \
             WHERE con.conrelid = ANY($1::int8[]::oid[]) AND con.contype = 'f' \
             ORDER BY con.conrelid, con.conname",
            params,
        ),
    )
    .map_err(pg_err)?;
    let mut by_oid: HashMap<i64, ObjectSchema> = HashMap::with_capacity(rels.len());
    for (oid, schema, name, kind) in &rels {
        by_oid.insert(
            *oid,
            ObjectSchema {
                name: name.clone(),
                schema: Some(schema.clone()),
                kind: kind.clone(),
                columns: Vec::new(),
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            },
        );
    }
    for r in &columns {
        let Some(o) = by_oid.get_mut(&r.get::<_, i64>(0)) else {
            continue;
        };
        let identity: String = r.get(5);
        let generated: String = r.get(6);
        o.columns.push(ColumnInfo {
            name: r.get(1),
            data_type: r.get(2),
            nullable: r.get(3),
            is_primary_key: r.get(7),
            default_value: r.get(4),
            is_auto_generated: matches!(identity.as_str(), "a" | "d"),
            origin: None,
            is_generated: !generated.is_empty(),
            on_update_expr: None,
            enum_values: r.get(8),
        });
    }
    for r in &indexes {
        let Some(o) = by_oid.get_mut(&r.get::<_, i64>(0)) else {
            continue;
        };
        let conname: Option<String> = r.get(5);
        let contype: Option<String> = r.get(6);
        o.indexes.push(IndexInfo {
            name: r.get(1),
            is_unique: r.get(2),
            is_primary: r.get(3),
            columns: r.get(4),
            constraint_name: match contype.as_deref() {
                Some("u") => conname,
                _ => None,
            },
            is_immutable: contype.as_deref() == Some("x"),
            ..Default::default()
        });
    }
    for r in &foreign_keys {
        let Some(o) = by_oid.get_mut(&r.get::<_, i64>(0)) else {
            continue;
        };
        o.foreign_keys.push(ForeignKeyInfo {
            name: Some(r.get(1)),
            columns: r.get(2),
            referenced_table: r.get(3),
            referenced_columns: r.get(4),
            referenced_database: None,
            on_delete: r.get::<_, Option<String>>(5).and_then(|c| pg_fk_action(&c)),
            on_update: r.get::<_, Option<String>>(6).and_then(|c| pg_fk_action(&c)),
        });
    }
    Ok(rels.iter().filter_map(|r| by_oid.remove(&r.0)).collect())
}

async fn redshift_objects_schema(
    client: &Client,
    rels: Vec<(i64, String, String, String)>,
) -> Result<Vec<ObjectSchema>> {
    use std::collections::HashSet;

    let oids: Vec<i64> = rels.iter().map(|r| r.0).collect();
    let col_query = columns_sql(PostgresFlavor::Redshift, &oids)
        .ok_or_else(|| MantaError::Driver("missing Redshift columns query".into()))?;
    let (columns, constraints, foreign_keys) = tokio::try_join!(
        client.query(&col_query, &[]),
        client.query(
            "SELECT kcu.table_schema::text, kcu.table_name::text, tco.constraint_name::text, \
                    tco.constraint_type::text, kcu.column_name::text \
             FROM information_schema.table_constraints tco \
             JOIN information_schema.key_column_usage kcu \
               ON tco.constraint_schema = kcu.constraint_schema \
              AND tco.constraint_name = kcu.constraint_name \
              AND tco.table_name = kcu.table_name \
             WHERE tco.constraint_type IN ('PRIMARY KEY', 'UNIQUE') \
               AND kcu.table_schema NOT IN ('pg_catalog','pg_internal','information_schema') \
             ORDER BY kcu.table_schema, kcu.table_name, tco.constraint_name, kcu.ordinal_position",
            &[],
        ),
        client.query(
            "SELECT kcu.table_schema::text, kcu.table_name::text, tco.constraint_name::text, \
                    kcu.column_name::text, \
                    rel_kcu.table_schema::text || '.' || rel_kcu.table_name::text, \
                    rel_kcu.column_name::text, \
                    rco.delete_rule::text, rco.update_rule::text \
             FROM information_schema.table_constraints tco \
             JOIN information_schema.key_column_usage kcu \
               ON tco.constraint_schema = kcu.constraint_schema \
              AND tco.constraint_name = kcu.constraint_name \
              AND tco.table_name = kcu.table_name \
             JOIN information_schema.referential_constraints rco \
               ON tco.constraint_schema = rco.constraint_schema \
              AND tco.constraint_name = rco.constraint_name \
             JOIN information_schema.key_column_usage rel_kcu \
               ON rco.unique_constraint_schema = rel_kcu.constraint_schema \
              AND rco.unique_constraint_name = rel_kcu.constraint_name \
              AND kcu.ordinal_position = rel_kcu.ordinal_position \
             WHERE tco.constraint_type = 'FOREIGN KEY' \
               AND kcu.table_schema NOT IN ('pg_catalog','pg_internal','information_schema') \
             ORDER BY kcu.table_schema, kcu.table_name, tco.constraint_name, kcu.ordinal_position",
            &[],
        ),
    )
    .map_err(pg_err)?;

    let mut by_oid: HashMap<i64, ObjectSchema> = HashMap::with_capacity(rels.len());
    let mut oid_by_name: HashMap<(String, String), i64> = HashMap::with_capacity(rels.len());
    for (oid, schema, name, kind) in &rels {
        oid_by_name.insert((schema.clone(), name.clone()), *oid);
        by_oid.insert(
            *oid,
            ObjectSchema {
                name: name.clone(),
                schema: Some(schema.clone()),
                kind: kind.clone(),
                columns: Vec::new(),
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            },
        );
    }

    let mut pk_cols: HashSet<(i64, String)> = HashSet::new();
    let mut idx_groups: Vec<(i64, String, bool, Vec<String>)> = Vec::new();
    let mut idx_lookup: HashMap<(i64, String), usize> = HashMap::new();
    for r in &constraints {
        let schema: String = r.get(0);
        let table: String = r.get(1);
        let Some(&oid) = oid_by_name.get(&(schema, table)) else {
            continue;
        };
        let cname: String = r.get(2);
        let ctype: String = r.get(3);
        let col: String = r.get(4);
        let is_primary = ctype == "PRIMARY KEY";
        if is_primary {
            pk_cols.insert((oid, col.clone()));
        }
        if let Some(&pos) = idx_lookup.get(&(oid, cname.clone())) {
            idx_groups[pos].3.push(col);
        } else {
            let pos = idx_groups.len();
            idx_lookup.insert((oid, cname.clone()), pos);
            idx_groups.push((oid, cname, is_primary, vec![col]));
        }
    }
    for (oid, cname, is_primary, cols) in idx_groups {
        if let Some(o) = by_oid.get_mut(&oid) {
            o.indexes.push(IndexInfo {
                name: cname.clone(),
                columns: cols,
                is_unique: true,
                is_primary,
                constraint_name: Some(cname),
                is_immutable: false,
                ..Default::default()
            });
        }
    }

    for r in &columns {
        let oid: i64 = r.get(0);
        let Some(o) = by_oid.get_mut(&oid) else {
            continue;
        };
        let col_name: String = r.get(1);
        let default_value: Option<String> = r.get(4);
        let is_auto_generated = default_value
            .as_deref()
            .is_some_and(|d| d.starts_with("\"identity\"(") || d.starts_with("identity("));
        let is_primary_key = pk_cols.contains(&(oid, col_name.clone()));
        o.columns.push(ColumnInfo {
            name: col_name,
            data_type: r.get(2),
            nullable: r.get(3),
            is_primary_key,
            default_value,
            is_auto_generated,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        });
    }

    let mut fk_groups: Vec<(i64, ForeignKeyInfo)> = Vec::new();
    let mut fk_lookup: HashMap<(i64, String), usize> = HashMap::new();
    for r in &foreign_keys {
        let schema: String = r.get(0);
        let table: String = r.get(1);
        let Some(&oid) = oid_by_name.get(&(schema, table)) else {
            continue;
        };
        let cname: String = r.get(2);
        let col: String = r.get(3);
        let ref_table: String = r.get(4);
        let ref_col: String = r.get(5);
        let on_delete: Option<String> = r.get(6);
        let on_update: Option<String> = r.get(7);
        if let Some(&pos) = fk_lookup.get(&(oid, cname.clone())) {
            fk_groups[pos].1.columns.push(col);
            fk_groups[pos].1.referenced_columns.push(ref_col);
        } else {
            let pos = fk_groups.len();
            fk_lookup.insert((oid, cname.clone()), pos);
            fk_groups.push((
                oid,
                ForeignKeyInfo {
                    name: Some(cname),
                    columns: vec![col],
                    referenced_table: ref_table,
                    referenced_columns: vec![ref_col],
                    referenced_database: None,
                    on_delete: on_delete.filter(|s| !s.is_empty()),
                    on_update: on_update.filter(|s| !s.is_empty()),
                },
            ));
        }
    }
    for (oid, fk) in fk_groups {
        if let Some(o) = by_oid.get_mut(&oid) {
            o.foreign_keys.push(fk);
        }
    }

    Ok(rels.iter().filter_map(|r| by_oid.remove(&r.0)).collect())
}

#[async_trait]
impl DriverAdapter for PostgresDriver {
    fn engine(&self) -> EngineKind {
        self.engine
    }

    fn capabilities(&self) -> DriverCapabilities {
        self.flavor.capabilities()
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        match self.flavor {
            PostgresFlavor::Postgres | PostgresFlavor::Redshift => {
                let conn = self.acquire("").await?;
                let rows = conn
                    .client()
                    .query(
                        "SELECT datname::text FROM pg_database \
                         WHERE NOT datistemplate AND datallowconn ORDER BY 1",
                        &[],
                    )
                    .await
                    .map_err(pg_err)?;
                Ok(rows.iter().map(|r| r.get(0)).collect())
            }
            PostgresFlavor::QuestDb => {
                if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(MantaError::Connection("connection is closed".into()));
                }
                Ok(vec![self.default_db.clone()])
            }
        }
    }

    /// `object` is a table name, or `schema.table` to disambiguate.
    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let conn = self.acquire(database).await?;
        let client = conn.client();
        let resolved_db = if database.is_empty() {
            self.default_db.clone()
        } else {
            database.to_string()
        };
        match self.flavor {
            PostgresFlavor::QuestDb => return questdb_get_schema(client, &resolved_db, object).await,
            PostgresFlavor::Postgres | PostgresFlavor::Redshift => {}
        }
        let sql = list_relations_sql(self.flavor, object.is_some())
            .ok_or_else(|| MantaError::Driver("missing relations query".into()))?;
        let found = match (self.flavor, object) {
            (PostgresFlavor::Postgres, _) => {
                client.query(sql, &[&object]).await.map_err(pg_err)?
            }
            (PostgresFlavor::Redshift, Some(o)) => client.query(sql, &[&o]).await.map_err(pg_err)?,
            (PostgresFlavor::Redshift, None) => client.query(sql, &[]).await.map_err(pg_err)?,
            (PostgresFlavor::QuestDb, _) => unreachable!("handled above"),
        };
        if let Some(o) = object
            && found.is_empty()
        {
            return Err(MantaError::Driver(format!("object not found: {o}")));
        }
        let rels = found
            .iter()
            .map(|r| {
                let kind: String = r.get(3);
                (r.get(0), r.get(1), r.get(2), kind_label(&kind).to_string())
            })
            .collect();
        let objects = objects_schema(client, self.flavor, rels).await?;
        Ok(SchemaSummary {
            database: resolved_db,
            objects,
        })
    }

    async fn list_routines(&self, database: &str) -> Result<Vec<RoutineInfo>> {
        if !self.flavor.supports_routines() {
            return Ok(Vec::new());
        }
        let fn_sql = list_functions_sql(self.flavor)
            .ok_or_else(|| MantaError::Driver("missing functions query".into()))?;
        let conn = self.acquire(database).await?;
        let client = conn.client();
        let mut out = Vec::new();
        let rows = client.query(fn_sql, &[]).await.map_err(pg_err)?;
        for r in &rows {
            let prokind: String = r.get(0);
            out.push(RoutineInfo {
                kind: if prokind == "p" {
                    RoutineKind::Procedure
                } else {
                    RoutineKind::Function
                },
                schema: Some(r.get(1)),
                name: r.get(2),
                signature: Some(r.get(3)),
                table: None,
            });
        }
        if let Some(trigger_sql) = list_triggers_sql(self.flavor) {
            let rows = client.query(trigger_sql, &[]).await.map_err(pg_err)?;
            for r in &rows {
                out.push(RoutineInfo {
                    kind: RoutineKind::Trigger,
                    schema: Some(r.get(0)),
                    name: r.get(1),
                    signature: None,
                    table: Some(r.get(2)),
                });
            }
        }
        if let Some(seq_sql) = list_sequences_sql(self.flavor) {
            let rows = client.query(seq_sql, &[]).await.map_err(pg_err)?;
            for r in &rows {
                out.push(RoutineInfo {
                    kind: RoutineKind::Sequence,
                    schema: Some(r.get(0)),
                    name: r.get(1),
                    signature: None,
                    table: None,
                });
            }
        }
        out.sort_by(|a, b| {
            (a.kind, &a.schema, &a.name, &a.signature).cmp(&(
                b.kind,
                &b.schema,
                &b.name,
                &b.signature,
            ))
        });
        Ok(out)
    }

    async fn view_definition(
        &self,
        database: &str,
        schema: Option<&str>,
        name: &str,
    ) -> Result<Option<String>> {
        if !self.flavor.supports_views() {
            return Ok(None);
        }
        let conn = self.acquire(database).await?;
        let client = conn.client();
        let schema = schema.filter(|s| !s.is_empty()).unwrap_or("public");
        let Some(row) = client
            .query_opt(
                "SELECT pg_get_viewdef(c.oid, true) \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind = 'v' AND n.nspname = $1 AND c.relname = $2",
                &[&schema, &name],
            )
            .await
            .map_err(pg_err)?
        else {
            return Ok(None);
        };
        let body: String = row.get(0);
        let qualified = quote_qualified(self.engine, Some(schema), name);
        Ok(Some(format!("CREATE OR REPLACE VIEW {qualified} AS\n{body}")))
    }

    async fn routine_definition(
        &self,
        database: &str,
        routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        if !self.flavor.supports_routines() {
            return Ok(None);
        }
        let conn = self.acquire(database).await?;
        let client = conn.client();
        let schema = routine.schema.as_deref().unwrap_or_default();
        let prop = |k: &str, v: String| (k.to_string(), v);
        match (self.flavor, routine.kind) {
            (
                PostgresFlavor::Postgres | PostgresFlavor::Redshift,
                RoutineKind::Function | RoutineKind::Procedure,
            ) => {
                let sig = routine.signature.as_deref().unwrap_or_default();
                let sql = match self.flavor {
                    PostgresFlavor::Postgres => {
                        "SELECT pg_get_functiondef(p.oid), l.lanname::text, p.provolatile::text, \
                                pg_get_function_result(p.oid), pg_get_userbyid(p.proowner)::text, \
                                p.prokind::text \
                         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                         JOIN pg_language l ON l.oid = p.prolang \
                         WHERE n.nspname = $1 AND p.proname = $2 AND p.prokind IN ('f','p') \
                           AND pg_get_function_identity_arguments(p.oid) = $3"
                    }
                    PostgresFlavor::Redshift => {
                        "SELECT p.prosrc::text, l.lanname::text, p.provolatile::text, \
                                CASE WHEN p.prorettype = 0 THEN 'void' ELSE format_type(p.prorettype, NULL) END, \
                                pg_get_userbyid(p.proowner)::text, \
                                CASE WHEN p.prorettype = 0 THEN 'p' ELSE 'f' END \
                         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                         JOIN pg_language l ON l.oid = p.prolang \
                         WHERE n.nspname = $1 AND p.proname = $2 AND NOT p.proisagg \
                           AND oidvectortypes(p.proargtypes)::text = $3"
                    }
                    PostgresFlavor::QuestDb => unreachable!("handled by supports_routines"),
                };
                let Some(r) = client
                    .query_opt(sql, &[&schema, &routine.name, &sig])
                    .await
                    .map_err(pg_err)?
                else {
                    return Ok(None);
                };
                let volatility: String = r.get(2);
                let prokind: String = r.get(5);
                let mut properties = vec![
                    prop("language", r.get(1)),
                    prop(
                        "volatility",
                        match volatility.as_str() {
                            "i" => "immutable",
                            "s" => "stable",
                            _ => "volatile",
                        }
                        .to_string(),
                    ),
                ];
                if prokind == "f" {
                    properties.push(prop("returns", r.get(3)));
                }
                properties.push(prop("owner", r.get(4)));
                Ok(Some(RoutineDefinition {
                    ddl: r.get::<_, Option<String>>(0),
                    properties,
                }))
            }
            (PostgresFlavor::Postgres, RoutineKind::Trigger) => {
                let table = routine.table.as_deref().unwrap_or_default();
                let (tschema, tname) = split_object(table);
                let Some(r) = client
                    .query_opt(
                        "SELECT pg_get_triggerdef(t.oid, true), t.tgtype::int2, t.tgenabled::text, \
                                t.tgfoid::regprocedure::text \
                         FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
                         JOIN pg_namespace n ON n.oid = c.relnamespace \
                         WHERE NOT t.tgisinternal AND n.nspname = $1 AND c.relname = $2 \
                           AND t.tgname = $3",
                        &[&tschema.unwrap_or(schema), &tname, &routine.name],
                    )
                    .await
                    .map_err(pg_err)?
                else {
                    return Ok(None);
                };
                let (timing, events, level) = decode_tgtype(r.get(1));
                let enabled: String = r.get(2);
                Ok(Some(RoutineDefinition {
                    ddl: Some(r.get(0)),
                    properties: vec![
                        prop("table", table.to_string()),
                        prop("timing", timing.to_string()),
                        prop("events", events),
                        prop("level", level.to_string()),
                        prop(
                            "enabled",
                            match enabled.as_str() {
                                "D" => "disabled",
                                "R" => "replica",
                                "A" => "always",
                                _ => "enabled",
                            }
                            .to_string(),
                        ),
                        prop("function", r.get(3)),
                    ],
                }))
            }
            (PostgresFlavor::Postgres, RoutineKind::Sequence) => {
                let Some(r) = client
                    .query_opt(
                        "SELECT s.data_type::text, s.start_value, s.increment_by, s.min_value, \
                                s.max_value, s.cycle, s.last_value, \
                                (SELECT tc.relname::text || '.' || a.attname::text \
                                   FROM pg_depend d \
                                   JOIN pg_class tc ON tc.oid = d.refobjid \
                                   JOIN pg_attribute a ON a.attrelid = d.refobjid \
                                                      AND a.attnum = d.refobjsubid \
                                  WHERE d.objid = c.oid AND d.classid = 'pg_class'::regclass \
                                    AND d.deptype IN ('a','i') LIMIT 1) \
                         FROM pg_sequences s \
                         JOIN pg_namespace n ON n.nspname = s.schemaname \
                         JOIN pg_class c ON c.relnamespace = n.oid AND c.relname = s.sequencename \
                         WHERE s.schemaname = $1 AND s.sequencename = $2",
                        &[&schema, &routine.name],
                    )
                    .await
                    .map_err(pg_err)?
                else {
                    return Ok(None);
                };
                let data_type: String = r.get(0);
                let (start, inc, min, max): (i64, i64, i64, i64) =
                    (r.get(1), r.get(2), r.get(3), r.get(4));
                let ddl = compose_sequence_ddl(
                    schema,
                    &routine.name,
                    &data_type,
                    start,
                    inc,
                    min,
                    max,
                    r.get(5),
                );
                let mut properties = vec![
                    prop("type", data_type),
                    prop("start", start.to_string()),
                    prop("increment", inc.to_string()),
                ];
                if let Some(v) = r.get::<_, Option<i64>>(6) {
                    properties.push(prop("last value", v.to_string()));
                }
                if let Some(v) = r.get::<_, Option<String>>(7) {
                    properties.push(prop("owned by", v));
                }
                Ok(Some(RoutineDefinition {
                    ddl: Some(ddl),
                    properties,
                }))
            }
            (PostgresFlavor::Redshift, RoutineKind::Trigger | RoutineKind::Sequence)
            | (
                PostgresFlavor::Postgres | PostgresFlavor::Redshift,
                RoutineKind::Event | RoutineKind::Macro,
            )
            | (PostgresFlavor::QuestDb, _) => Ok(None),
        }
    }

    async fn referencing_keys(&self, database: &str, object: &str) -> Result<Vec<ReferencingKey>> {
        if !self.flavor.supports_foreign_keys() {
            return Ok(Vec::new());
        }
        let (schema, table) = split_object(object);
        let conn = self.acquire(database).await?;
        match self.flavor {
            PostgresFlavor::Postgres => {
                let qualified = quote_qualified(self.engine, schema, table);
                let rows = conn
                    .client()
                    .query(
                        "SELECT con.conname::text, \
                                format('%s.%s', cn.nspname, cc.relname), \
                                ARRAY(SELECT a.attname::text \
                                      FROM unnest(con.conkey) WITH ORDINALITY k(attnum, ord) \
                                      JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.attnum \
                                      ORDER BY k.ord), \
                                ARRAY(SELECT a.attname::text \
                                      FROM unnest(con.confkey) WITH ORDINALITY k(attnum, ord) \
                                      JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.attnum \
                                      ORDER BY k.ord) \
                         FROM pg_constraint con \
                         JOIN pg_class cc ON cc.oid = con.conrelid \
                         JOIN pg_namespace cn ON cn.oid = cc.relnamespace \
                         WHERE con.contype = 'f' AND con.confrelid = $1::text::regclass \
                         ORDER BY cn.nspname, cc.relname, con.conname",
                        &[&qualified],
                    )
                    .await
                    .map_err(pg_err)?;
                Ok(rows
                    .iter()
                    .map(|r| ReferencingKey {
                        name: Some(r.get(0)),
                        table: r.get(1),
                        database: None,
                        columns: r.get(2),
                        referenced_columns: r.get(3),
                    })
                    .collect())
            }
            PostgresFlavor::Redshift => {
                let target_schema = schema.unwrap_or("public");
                let rows = conn
                    .client()
                    .query(
                        "SELECT tco.constraint_name::text, \
                                kcu.table_schema::text || '.' || kcu.table_name::text, \
                                kcu.column_name::text, \
                                rel_kcu.column_name::text \
                         FROM information_schema.table_constraints tco \
                         JOIN information_schema.key_column_usage kcu \
                           ON tco.constraint_schema = kcu.constraint_schema \
                          AND tco.constraint_name = kcu.constraint_name \
                          AND tco.table_name = kcu.table_name \
                         JOIN information_schema.referential_constraints rco \
                           ON tco.constraint_schema = rco.constraint_schema \
                          AND tco.constraint_name = rco.constraint_name \
                         JOIN information_schema.key_column_usage rel_kcu \
                           ON rco.unique_constraint_schema = rel_kcu.constraint_schema \
                          AND rco.unique_constraint_name = rel_kcu.constraint_name \
                          AND kcu.ordinal_position = rel_kcu.ordinal_position \
                         WHERE tco.constraint_type = 'FOREIGN KEY' \
                           AND rel_kcu.table_schema = $1 \
                           AND rel_kcu.table_name = $2 \
                         ORDER BY kcu.table_schema, kcu.table_name, tco.constraint_name, kcu.ordinal_position",
                        &[&target_schema, &table],
                    )
                    .await
                    .map_err(pg_err)?;
                let mut out: Vec<ReferencingKey> = Vec::new();
                let mut by_key: HashMap<(String, String), usize> = HashMap::new();
                for r in &rows {
                    let cname: String = r.get(0);
                    let child_table: String = r.get(1);
                    let child_col: String = r.get(2);
                    let ref_col: String = r.get(3);
                    if let Some(&pos) = by_key.get(&(child_table.clone(), cname.clone())) {
                        out[pos].columns.push(child_col);
                        out[pos].referenced_columns.push(ref_col);
                    } else {
                        let pos = out.len();
                        by_key.insert((child_table.clone(), cname.clone()), pos);
                        out.push(ReferencingKey {
                            name: Some(cname),
                            table: child_table,
                            database: None,
                            columns: vec![child_col],
                            referenced_columns: vec![ref_col],
                        });
                    }
                }
                Ok(out)
            }
            PostgresFlavor::QuestDb => Ok(Vec::new()),
        }
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let (schema, table) = if self.flavor.capabilities().supports_schemas {
            split_object(&req.object)
        } else {
            (None, req.object.as_str())
        };
        let table = table.to_string();
        let schema = schema.map(str::to_string);
        let req = PageRequest {
            object: table,
            ..req
        };
        let has_ctid = self
            .engine
            .spec()
            .sql
            .is_some_and(|s| s.hidden_row_id == HiddenRowId::PostgresCtid);
        // Validate the unpaginated SELECT (and COUNT) before executing because QuestDB's native
        // `LIMIT lo, hi` pagination syntax is outside sqlparser's PostgreSqlDialect grammar.
        let select_sql = match self.flavor {
            PostgresFlavor::QuestDb => questdb_select_and_count_sql(self.engine, &req).0,
            PostgresFlavor::Postgres | PostgresFlavor::Redshift => build_select_sql_in(
                self.engine,
                schema.as_deref(),
                &req.object,
                req.filter.as_deref(),
                &req.sort,
            ),
        };
        // The raw `filter` is embedded in the SQL: only ever run it read-only.
        let (sql, count_sql) =
            build_page_sql_for_flavor(self.flavor, self.engine, schema.as_deref(), &req);
        validate_read_query(self.flavor, self.engine, &select_sql)?;
        validate_read_query(self.flavor, self.engine, &count_sql)?;
        let mut results = match self
            .read_only(database, &[(sql, None), (count_sql.clone(), None)], false)
            .await
        {
            Ok(mut res) => {
                if has_ctid
                    && req.include_row_id
                    && let Some(page) = res.first_mut()
                {
                    strip_hidden_row_id(page, PG_CTID_COL);
                }
                res
            }
            Err(_) if has_ctid && req.include_row_id => {
                let fallback = PageRequest {
                    include_row_id: false,
                    ..req
                };
                let (fallback_sql, _) = build_page_sql_for_flavor(
                    self.flavor,
                    self.engine,
                    schema.as_deref(),
                    &fallback,
                );
                self.read_only(database, &[(fallback_sql, None), (count_sql, None)], false)
                    .await?
            }
            Err(e) => return Err(e),
        };
        let count = results.pop().expect("two results");
        let mut page = results.pop().expect("two results");
        page.total_count = match count.rows.first().and_then(|r| r.first()) {
            Some(Value::Int(n)) if *n >= 0 => Some(*n as u64),
            Some(Value::Text(s)) => s.parse::<u64>().ok(),
            _ => None,
        };
        Ok(page)
    }

    async fn stream_read(
        &self,
        database: &str,
        source: ReadSource,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        let batch = batch.max(1);
        let sql = match source {
            ReadSource::Query(sql) => sql,
            ReadSource::Object {
                object,
                filter,
                sort,
            } => {
                let (schema, table) = if self.flavor.capabilities().supports_schemas {
                    split_object(&object)
                } else {
                    (None, object.as_str())
                };
                build_select_sql_in(self.engine, schema, table, filter.as_deref(), &sort)
            }
        };
        validate_read_query(self.flavor, self.engine, &sql)?;
        let mut conn = self.acquire(database).await?;
        conn.dirty = true;
        let prefix = self
            .flavor
            .capabilities()
            .supports_transactions
            .then_some("BEGIN READ ONLY");
        let mut exec = self.track(&conn, prefix).await?;
        let mut plain = true;
        let result = run_stream(conn.client(), self.flavor, &sql, batch, &tx, &mut plain).await;
        if result.is_err() && self.flavor.uses_simple_protocol_only() {
            plain = false;
        }
        finish_exec(&mut exec);
        let rolled_back = conn.reset_read(plain).await;
        let sent = result?;
        rolled_back?;
        Ok(sent)
    }

    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        validate_read_query(self.flavor, self.engine, query)?;
        let mut r = self
            .read_only(database, &[(query.to_string(), limit)], true)
            .await?;
        Ok(r.pop().expect("one result"))
    }

    /// `rows_affected` is the sum of the command counts of every statement in the batch
    /// (a `SELECT` in the batch contributes the number of rows it returned).
    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let supports_tx = self.flavor.capabilities().supports_transactions;
        let mut conn = self.acquire(database).await?;
        conn.dirty = true;
        let mut exec = self.track(&conn, None).await?;
        let start = Instant::now();
        let batch = conn.client().simple_query(statement).await;
        finish_exec(&mut exec);
        let msgs = match batch {
            Ok(m) => m,
            Err(e) => {
                if supports_tx {
                    // Success makes the connection clean again; failure keeps it discarded.
                    let _ = conn.rollback().await;
                }
                return Err(pg_err(e));
            }
        };
        let rows_affected = msgs
            .iter()
            .filter_map(|m| match m {
                SimpleQueryMessage::CommandComplete(n) => Some(*n),
                _ => None,
            })
            .sum();
        let Some(probe_sql) = open_transaction_probe_sql(self.flavor) else {
            return Ok(QueryResult {
                rows_affected,
                execution_time_ms: start.elapsed().as_millis() as u64,
                ..Default::default()
            });
        };
        let probe = conn
            .client()
            .simple_query(probe_sql)
            .await
            .map_err(pg_err)
            .and_then(|msgs| {
                probe_says_open(msgs.iter().find_map(|m| match m {
                    SimpleQueryMessage::Row(row) => row.get(0),
                    _ => None,
                }))
            });
        match probe {
            Ok(false) => {
                conn.dirty = false;
                Ok(QueryResult {
                    rows_affected,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
            Ok(true) => {
                let _ = conn.rollback().await;
                Err(MantaError::QueryRejected(
                    "statement left a transaction open".into(),
                ))
            }
            Err(e) => {
                let _ = conn.rollback().await;
                Err(e)
            }
        }
    }

    async fn execute_script(
        &self,
        database: &str,
        statements: &[String],
        wrap_tx: bool,
        row_limit: Option<usize>,
    ) -> Result<ScriptRunResult> {
        let supports_tx = self.flavor.capabilities().supports_transactions;
        if wrap_tx && !supports_tx {
            return Err(MantaError::Unsupported(format!(
                "{} does not support transactional script execution",
                self.engine.spec().label
            )));
        }
        if statements.is_empty() {
            return Ok(ScriptRunResult::default());
        }
        let mut conn = self.acquire(database).await?;
        // Always discard this connection on drop so script-level session directives
        // (`SET`, `CREATE TEMP TABLE`, `PREPARE`) never leak into the pool.
        conn.dirty = true;
        let mut exec = self.track(&conn, None).await?;
        let client = conn.client();
        let start = Instant::now();

        let out: Result<ScriptRunResult> = async {
            if wrap_tx {
                client.batch_execute("BEGIN").await.map_err(pg_err)?;
            }
            let mut executed = 0u64;
            let mut total_rows_affected = 0u64;
            let mut last_result: Option<QueryResult> = None;
            let mut outcomes: Vec<ScriptStatementOutcome> = Vec::new();

            for (idx, raw_sql) in statements.iter().enumerate() {
                let sql = raw_sql.trim();
                if sql.is_empty() {
                    continue;
                }
                let stmt_num = idx + 1;
                let stmt_start = Instant::now();
                // Bound memory for large SELECTs inside wrapped transactions using a cursor,
                // falling back cleanly to `simple_query` if a cursor cannot be declared.
                let msgs = if wrap_tx
                    && self.flavor.supports_savepoints()
                    && let Some(limit) = row_limit
                    && starts_with_query_keyword(sql)
                    && declare_cursor_for_read(client, self.flavor, sql, false)
                        .await
                        .unwrap_or(false)
                {
                    let fetch = format!("FETCH FORWARD {} FROM {CURSOR}", limit.saturating_add(1));
                    let fetched = client.simple_query(&fetch).await;
                    let closed = close_cursor(client, self.flavor).await;
                    match (fetched, closed) {
                        (Ok(m), Ok(())) => m,
                        (Err(e), _) => {
                            if supports_tx {
                                let _ = client.batch_execute("ROLLBACK").await;
                            }
                            return Err(MantaError::Driver(format!(
                                "Statement #{stmt_num} failed: {}",
                                pg_err(e)
                            )));
                        }
                        (_, Err(e)) => {
                            if supports_tx {
                                let _ = client.batch_execute("ROLLBACK").await;
                            }
                            return Err(MantaError::Driver(format!(
                                "Statement #{stmt_num} failed: {e}"
                            )));
                        }
                    }
                } else {
                    match client.simple_query(sql).await {
                        Ok(m) => m,
                        Err(e) => {
                            if supports_tx {
                                let _ = client.batch_execute("ROLLBACK").await;
                            }
                            return Err(MantaError::Driver(format!(
                                "Statement #{stmt_num} failed: {}",
                                pg_err(e)
                            )));
                        }
                    }
                };
                let mut columns: Vec<ColumnInfo> = Vec::new();
                let mut has_row_desc = false;
                let mut rows: Vec<Vec<Value>> = Vec::new();
                let mut truncated = false;
                let mut cmd_count = 0u64;

                for msg in &msgs {
                    match msg {
                        SimpleQueryMessage::RowDescription(cols) => {
                            has_row_desc = true;
                            columns = cols
                                .iter()
                                .map(|c| ColumnInfo {
                                    name: c.name().to_string(),
                                    data_type: String::new(),
                                    nullable: true,
                                    is_primary_key: false,
                                    default_value: None,
                                    is_auto_generated: false,
                                    origin: None,
                                    is_generated: false,
                                    on_update_expr: None,
                                    enum_values: Vec::new(),
                                })
                                .collect();
                        }
                        SimpleQueryMessage::Row(r) => {
                            if !has_row_desc {
                                has_row_desc = true;
                                columns = r
                                    .columns()
                                    .iter()
                                    .map(|c| ColumnInfo {
                                        name: c.name().to_string(),
                                        data_type: String::new(),
                                        nullable: true,
                                        is_primary_key: false,
                                        default_value: None,
                                        is_auto_generated: false,
                                        origin: None,
                                        is_generated: false,
                                        on_update_expr: None,
                                        enum_values: Vec::new(),
                                    })
                                    .collect();
                            }
                            if row_limit.is_some_and(|l| rows.len() >= l) {
                                truncated = true;
                            } else {
                                let vals = (0..columns.len())
                                    .map(|i| {
                                        r.get(i)
                                            .map_or(Value::Null, |s| Value::Text(s.to_string()))
                                    })
                                    .collect();
                                rows.push(vals);
                            }
                        }
                        SimpleQueryMessage::CommandComplete(n) => {
                            cmd_count += *n;
                        }
                        _ => {}
                    }
                }

                if has_row_desc {
                    let dml_returning = starts_with_dml_keyword(sql);
                    let stmt_affected = if dml_returning { cmd_count } else { 0 };
                    total_rows_affected += stmt_affected;
                    let elapsed_ms = stmt_start.elapsed().as_millis() as u64;
                    let qr = QueryResult {
                        columns,
                        rows,
                        rows_affected: stmt_affected,
                        execution_time_ms: elapsed_ms,
                        truncated,
                        total_count: None,
                        row_ids: Vec::new(),
                    };
                    outcomes.push(ScriptStatementOutcome {
                        index: stmt_num,
                        sql_preview: script_sql_preview(sql),
                        rows_affected: stmt_affected,
                        execution_time_ms: elapsed_ms,
                        result: Some(qr.clone()),
                    });
                    last_result = Some(qr);
                } else {
                    total_rows_affected += cmd_count;
                    outcomes.push(ScriptStatementOutcome {
                        index: stmt_num,
                        sql_preview: script_sql_preview(sql),
                        rows_affected: cmd_count,
                        execution_time_ms: stmt_start.elapsed().as_millis() as u64,
                        result: None,
                    });
                }
                executed += 1;
            }

            if wrap_tx {
                if let Err(e) = client.batch_execute("COMMIT").await {
                    let _ = client.batch_execute("ROLLBACK").await;
                    return Err(pg_err(e));
                }
            } else if let Some(probe_sql) = open_transaction_probe_sql(self.flavor) {
                let probe = client
                    .simple_query(probe_sql)
                    .await
                    .map_err(pg_err)
                    .and_then(|msgs| {
                        probe_says_open(msgs.iter().find_map(|m| match m {
                            SimpleQueryMessage::Row(row) => row.get(0),
                            _ => None,
                        }))
                    });
                match probe {
                    Ok(false) => {}
                    Ok(true) => {
                        let _ = client.batch_execute("ROLLBACK").await;
                        return Err(MantaError::QueryRejected(
                            "script left a transaction open".into(),
                        ));
                    }
                    Err(e) => {
                        let _ = client.batch_execute("ROLLBACK").await;
                        return Err(e);
                    }
                }
            }

            Ok(ScriptRunResult {
                statements_executed: executed,
                total_rows_affected,
                execution_time_ms: start.elapsed().as_millis() as u64,
                last_result,
                outcomes,
            })
        }
        .await;

        finish_exec(&mut exec);
        out
    }

    async fn apply_edits(&self, database: &str, table: &str, edits: &[CellEdit]) -> Result<u64> {
        if !self.flavor.capabilities().supports_inline_edit {
            let msg = if self.flavor.capabilities().supports_transactions {
                format!(
                    "{} does not support inline cell editing; use the Query editor or staged row mutations",
                    self.engine.spec().label
                )
            } else {
                format!(
                    "{} does not support inline cell editing; use the Query editor instead",
                    self.engine.spec().label
                )
            };
            return Err(MantaError::Unsupported(msg));
        }
        let mutations: Vec<RowMutation> = edits.iter().cloned().map(RowMutation::Update).collect();
        self.apply_mutations(database, table, &mutations).await
    }

    async fn apply_mutations(
        &self,
        database: &str,
        table: &str,
        mutations: &[RowMutation],
    ) -> Result<u64> {
        if !self.flavor.capabilities().supports_transactions {
            return Err(MantaError::Unsupported(format!(
                "{} does not support transactional row mutations; use the Query editor instead",
                self.engine.spec().label
            )));
        }
        let (schema, table) = split_object(table);
        let mut conn = self.acquire(database).await?;
        // Discarded (not recycled) unless it completes; dropping the future cancels the
        // running statement server-side.
        conn.dirty = true;
        let mut exec = self.track(&conn, None).await?;
        let client = conn.obj.as_mut().expect("connection present");
        // Dropping `tx` on error rolls everything back.
        // The guard is disarmed however the body ends: only a dropped future may cancel.
        let out: Result<u64> = async {
            let tx = client.transaction().await.map_err(pg_err)?;
            let mut affected = 0u64;
            for mutation in mutations {
                let built: Result<(String, Vec<PgText<'_>>)> = match mutation {
                    RowMutation::Insert(insert) => Ok((
                        build_insert_sql_in(self.engine, schema, table, insert),
                        insert.values.iter().map(|(_, v)| PgText(v)).collect(),
                    )),
                    RowMutation::Update(edit) => build_edit_sql_in(self.engine, schema, table, edit)
                        .map(|sql| {
                            let params = edit_bind_values(edit).into_iter().map(PgText).collect();
                            (sql, params)
                        }),
                    RowMutation::Delete(delete) => {
                        build_delete_sql_in(self.engine, schema, table, delete).map(|sql| {
                            let params =
                                delete_bind_values(delete).into_iter().map(PgText).collect();
                            (sql, params)
                        })
                    }
                };
                let (sql, params) = match built {
                    Ok(pair) => pair,
                    Err(e) => {
                        let _ = tx.rollback().await;
                        return Err(e);
                    }
                };
                let stmt = match tx.prepare(&sql).await.map_err(pg_err) {
                    Ok(stmt) => stmt,
                    Err(e) => {
                        let _ = tx.rollback().await;
                        return Err(e);
                    }
                };
                let refs: Vec<&(dyn ToSql + Sync)> =
                    params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
                match tx.execute(&stmt, &refs).await.map_err(pg_err) {
                    Ok(n) => affected += n,
                    Err(e) => {
                        let _ = tx.rollback().await;
                        return Err(e);
                    }
                }
            }
            tx.commit().await.map_err(pg_err)?;
            Ok(affected)
        }
        .await;
        finish_exec(&mut exec);
        if out.is_ok() {
            conn.dirty = false;
        }
        out
    }

    async fn import_rows(
        &self,
        database: &str,
        plan: RowImportPlan,
        mut rx: tokio::sync::mpsc::Receiver<ImportBatchMsg>,
        progress_tx: tokio::sync::mpsc::Sender<RowImportProgress>,
    ) -> Result<RowImportOutcome> {
        let supports_tx = self.flavor.capabilities().supports_transactions;
        if !supports_tx {
            if plan.single_transaction {
                return Err(MantaError::Unsupported(format!(
                    "{} does not support single-transaction row import",
                    self.engine.spec().label
                )));
            }
            if plan.on_error == RowErrorPolicy::Rollback {
                return Err(MantaError::Unsupported(format!(
                    "{} does not support rollback row-import policy without transactions",
                    self.engine.spec().label
                )));
            }
        }
        if plan.columns.is_empty() {
            return Err(MantaError::QueryRejected(
                "import requires at least one column".into(),
            ));
        }
        if plan.single_transaction
            && !self.flavor.supports_savepoints()
            && matches!(plan.on_error, RowErrorPolicy::Skip)
        {
            return Err(MantaError::Unsupported(format!(
                "{} does not support SAVEPOINT; disable single-transaction mode for Skip error policy",
                self.engine.spec().label
            )));
        }
        let (schema, table) = if self.flavor.capabilities().supports_schemas {
            split_object(&plan.target_table)
        } else {
            (None, plan.target_table.as_str())
        };
        let cap = batch_row_cap(self.engine, plan.columns.len(), 500);
        let simple_only = self.flavor.uses_simple_protocol_only();
        let single_sql = if !simple_only {
            Some(build_batch_insert_sql_in(
                self.engine,
                schema,
                table,
                &plan.columns,
                1,
            )?)
        } else {
            None
        };

        let mut conn = self.acquire(database).await?;
        conn.dirty = true;
        let mut exec = self.track(&conn, None).await?;
        let client = conn.client();

        let mut clean_for_pool = false;
        let result: Result<RowImportOutcome> = async {
            if plan.single_transaction {
                client.batch_execute("BEGIN").await.map_err(pg_err)?;
            }
            if let Some(ddl) = &plan.create_table_sql
                && let Err(e) = client.batch_execute(ddl).await
            {
                if plan.single_transaction {
                    let _ = client.batch_execute("ROLLBACK").await;
                }
                return Err(pg_err(e));
            }

            let single_stmt = match single_sql.as_deref() {
                Some(sql) => match client.prepare(sql).await {
                    Ok(s) => Some(s),
                    Err(e) => {
                        if plan.single_transaction {
                            let _ = client.batch_execute("ROLLBACK").await;
                        }
                        return Err(pg_err(e));
                    }
                },
                None => None,
            };

            let mut total_inserted = 0u64;
            let mut total_failed = 0u64;
            let mut cached_batch: Option<(usize, tokio_postgres::Statement)> = None;

            loop {
                match rx.recv().await {
                    None => {
                        if plan.single_transaction {
                            let _ = client.batch_execute("ROLLBACK").await;
                        }
                        return Err(MantaError::Cancelled);
                    }
                    Some(ImportBatchMsg::Finish) => {
                        if plan.single_transaction {
                            client.batch_execute("COMMIT").await.map_err(pg_err)?;
                        }
                        clean_for_pool = true;
                        return Ok(RowImportOutcome {
                            inserted: total_inserted,
                            failed_count: total_failed,
                            rolled_back: false,
                            fatal_error: None,
                        });
                    }
                    Some(ImportBatchMsg::Batch(batch)) => {
                        for slice in batch.chunks(cap) {
                            if slice.is_empty() {
                                continue;
                            }
                            let use_sp = plan.single_transaction && self.flavor.supports_savepoints();
                            if use_sp {
                                client
                                    .batch_execute("SAVEPOINT manta_imp_batch")
                                    .await
                                    .map_err(pg_err)?;
                            }
                            let batch_res = if simple_only {
                                questdb_exec_batch(client, table, &plan.columns, slice).await
                            } else {
                                pg_exec_batch(
                                    client,
                                    self.engine,
                                    schema,
                                    table,
                                    &plan.columns,
                                    slice,
                                    &mut cached_batch,
                                )
                                .await
                            };
                            match batch_res {
                                Ok(()) => {
                                    if use_sp {
                                        client
                                            .batch_execute("RELEASE SAVEPOINT manta_imp_batch")
                                            .await
                                            .map_err(pg_err)?;
                                    }
                                    let n = slice.len() as u64;
                                    let last_rn = slice.last().map_or(0, |r| r.row_number);
                                    total_inserted += n;
                                    if progress_tx
                                        .send(RowImportProgress {
                                            inserted: n,
                                            failed: Vec::new(),
                                            last_row_number: last_rn,
                                        })
                                        .await
                                        .is_err()
                                    {
                                        if plan.single_transaction {
                                            let _ = client.batch_execute("ROLLBACK").await;
                                        }
                                        return Err(MantaError::Cancelled);
                                    }
                                }
                                Err(batch_err) => {
                                    if use_sp {
                                        let _ = client
                                            .batch_execute(
                                                "ROLLBACK TO SAVEPOINT manta_imp_batch; RELEASE SAVEPOINT manta_imp_batch;",
                                            )
                                            .await;
                                    }
                                    match plan.on_error {
                                        RowErrorPolicy::Rollback => {
                                            let mut fatal = FailedRow {
                                                row_number: slice[0].row_number,
                                                error: batch_err.to_string(),
                                            };
                                            if self.flavor.supports_savepoints()
                                                && let Some(stmt) = single_stmt.as_ref()
                                                && client
                                                    .batch_execute("SAVEPOINT manta_imp_probe")
                                                    .await
                                                    .is_ok()
                                            {
                                                for row in slice {
                                                    if let Err(e) = pg_exec_one(client, stmt, row).await {
                                                        fatal = FailedRow {
                                                            row_number: row.row_number,
                                                            error: e.to_string(),
                                                        };
                                                        break;
                                                    }
                                                }
                                                let _ = client
                                                    .batch_execute(
                                                        "ROLLBACK TO SAVEPOINT manta_imp_probe; RELEASE SAVEPOINT manta_imp_probe;",
                                                    )
                                                    .await;
                                            }
                                            let rb_ok = if plan.single_transaction {
                                                client.batch_execute("ROLLBACK").await.is_ok()
                                            } else {
                                                true
                                            };
                                            clean_for_pool = rb_ok;
                                            return Ok(RowImportOutcome {
                                                inserted: 0,
                                                failed_count: 1,
                                                rolled_back: rb_ok && plan.single_transaction,
                                                fatal_error: Some(fatal),
                                            });
                                        }
                                        RowErrorPolicy::StopKeep => {
                                            let mut batch_ok = 0u64;
                                            let mut last_rn = 0u64;
                                            for row in slice {
                                                let one_res = if let Some(stmt) = single_stmt.as_ref() {
                                                    pg_exec_one(client, stmt, row).await
                                                } else {
                                                    questdb_exec_batch(
                                                        client,
                                                        table,
                                                        &plan.columns,
                                                        std::slice::from_ref(row),
                                                    )
                                                    .await
                                                };
                                                match one_res {
                                                    Ok(()) => {
                                                        batch_ok += 1;
                                                        last_rn = row.row_number;
                                                        total_inserted += 1;
                                                    }
                                                    Err(e) => {
                                                        if batch_ok > 0 {
                                                            let _ = progress_tx
                                                                .send(RowImportProgress {
                                                                    inserted: batch_ok,
                                                                    failed: Vec::new(),
                                                                    last_row_number: last_rn,
                                                                })
                                                                .await;
                                                        }
                                                        clean_for_pool = !plan.single_transaction;
                                                        return Ok(RowImportOutcome {
                                                            inserted: total_inserted,
                                                            failed_count: total_failed + 1,
                                                            rolled_back: false,
                                                            fatal_error: Some(FailedRow {
                                                                row_number: row.row_number,
                                                                error: e.to_string(),
                                                            }),
                                                        });
                                                    }
                                                }
                                            }
                                            if batch_ok > 0
                                                && progress_tx
                                                    .send(RowImportProgress {
                                                        inserted: batch_ok,
                                                        failed: Vec::new(),
                                                        last_row_number: last_rn,
                                                    })
                                                    .await
                                                    .is_err()
                                            {
                                                return Err(MantaError::Cancelled);
                                            }
                                        }
                                        RowErrorPolicy::Skip => {
                                            let mut batch_ok = 0u64;
                                            let mut failed_rows = Vec::new();
                                            let last_rn = slice.last().map_or(0, |r| r.row_number);
                                            for row in slice {
                                                if use_sp {
                                                    client
                                                        .batch_execute("SAVEPOINT manta_imp_row")
                                                        .await
                                                        .map_err(pg_err)?;
                                                }
                                                let one_res = if let Some(stmt) = single_stmt.as_ref() {
                                                    pg_exec_one(client, stmt, row).await
                                                } else {
                                                    questdb_exec_batch(
                                                        client,
                                                        table,
                                                        &plan.columns,
                                                        std::slice::from_ref(row),
                                                    )
                                                    .await
                                                };
                                                match one_res {
                                                    Ok(()) => {
                                                        if use_sp {
                                                            client
                                                                .batch_execute(
                                                                    "RELEASE SAVEPOINT manta_imp_row",
                                                                )
                                                                .await
                                                                .map_err(pg_err)?;
                                                        }
                                                        batch_ok += 1;
                                                        total_inserted += 1;
                                                    }
                                                    Err(e) => {
                                                        if use_sp {
                                                            let _ = client
                                                                .batch_execute(
                                                                    "ROLLBACK TO SAVEPOINT manta_imp_row; RELEASE SAVEPOINT manta_imp_row;",
                                                                )
                                                                .await;
                                                        }
                                                        total_failed += 1;
                                                        failed_rows.push(FailedRow {
                                                            row_number: row.row_number,
                                                            error: e.to_string(),
                                                        });
                                                    }
                                                }
                                            }
                                            if progress_tx
                                                .send(RowImportProgress {
                                                    inserted: batch_ok,
                                                    failed: failed_rows,
                                                    last_row_number: last_rn,
                                                })
                                                .await
                                                .is_err()
                                            {
                                                if plan.single_transaction {
                                                    let _ = client.batch_execute("ROLLBACK").await;
                                                }
                                                return Err(MantaError::Cancelled);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        .await;

        finish_exec(&mut exec);
        if clean_for_pool {
            conn.dirty = false;
        }
        result
    }

    async fn import_sql(
        &self,
        database: &str,
        single_transaction: bool,
        continue_on_error: bool,
        mut rx: tokio::sync::mpsc::Receiver<SqlStreamMsg>,
        progress_tx: tokio::sync::mpsc::Sender<SqlImportProgress>,
    ) -> Result<SqlImportOutcome> {
        let supports_tx = self.flavor.capabilities().supports_transactions;
        if single_transaction && !supports_tx {
            return Err(MantaError::Unsupported(format!(
                "{} does not support single-transaction SQL import",
                self.engine.spec().label
            )));
        }
        let mut conn = self.acquire(database).await?;
        // Always discard this connection on drop so session directives inside SQL dumps
        // (`SET search_path`, `SET work_mem`, etc.) never leak back into the pool.
        conn.dirty = true;
        let mut exec = self.track(&conn, None).await?;
        let client = conn.client();

        let result: Result<SqlImportOutcome> = async {
            if single_transaction {
                client.batch_execute("BEGIN").await.map_err(pg_err)?;
            }
            let mut executed = 0u64;
            let mut failed_count = 0u64;

            loop {
                match rx.recv().await {
                    None => {
                        if supports_tx {
                            let _ = client.batch_execute("ROLLBACK").await;
                        }
                        return Err(MantaError::Cancelled);
                    }
                    Some(SqlStreamMsg::Finish) => {
                        if single_transaction {
                            client.batch_execute("COMMIT").await.map_err(pg_err)?;
                        }
                        return Ok(SqlImportOutcome {
                            executed,
                            failed_count,
                            rolled_back: false,
                            fatal_error: None,
                        });
                    }
                    Some(SqlStreamMsg::Statement(SqlChunk { index, line, sql })) => {
                        match client.simple_query(&sql).await {
                            Ok(_) => {
                                executed += 1;
                                if progress_tx
                                    .send(SqlImportProgress {
                                        executed: 1,
                                        failed: None,
                                    })
                                    .await
                                    .is_err()
                                {
                                    if supports_tx {
                                        let _ = client.batch_execute("ROLLBACK").await;
                                    }
                                    return Err(MantaError::Cancelled);
                                }
                            }
                            Err(e) => {
                                let failed = FailedStatement {
                                    index,
                                    line,
                                    snippet: pg_sql_snippet(&sql),
                                    error: pg_err(e).to_string(),
                                };
                                if continue_on_error && !single_transaction {
                                    failed_count += 1;
                                    if progress_tx
                                        .send(SqlImportProgress {
                                            executed: 0,
                                            failed: Some(failed),
                                        })
                                        .await
                                        .is_err()
                                    {
                                        if supports_tx {
                                            let _ = client.batch_execute("ROLLBACK").await;
                                        }
                                        return Err(MantaError::Cancelled);
                                    }
                                } else {
                                    if supports_tx {
                                        let _ = client.batch_execute("ROLLBACK").await;
                                    }
                                    return Ok(SqlImportOutcome {
                                        executed: if single_transaction { 0 } else { executed },
                                        failed_count: failed_count + 1,
                                        rolled_back: single_transaction,
                                        fatal_error: Some(failed),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        .await;

        finish_exec(&mut exec);
        result
    }

    async fn close(&self) -> Result<()> {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        let pools: Vec<Pool> = self
            .pools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, p)| p)
            .collect();
        for p in pools {
            p.close();
        }
        self.execs.clear();
        drop(self.tunnel.lock().unwrap_or_else(|e| e.into_inner()).take());
        Ok(())
    }
}

fn pg_sql_snippet(sql: &str) -> String {
    let trimmed = sql.trim();
    let mut out: String = trimmed
        .chars()
        .take(120)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if trimmed.chars().count() > 120 {
        out.push('…');
    }
    out
}

async fn questdb_get_schema(
    client: &Client,
    database: &str,
    object: Option<&str>,
) -> Result<SchemaSummary> {
    let tables_sql = questdb_tables_sql(object);
    let table_msgs = client.simple_query(&tables_sql).await.map_err(pg_err)?;
    let mut table_rows = Vec::new();
    for msg in &table_msgs {
        if let SimpleQueryMessage::Row(r) = msg {
            let name = r.get(0).unwrap_or_default().to_string();
            let designated_ts = r
                .get(1)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if !name.is_empty() {
                table_rows.push((name, designated_ts));
            }
        }
    }
    if let Some(o) = object
        && table_rows.is_empty()
    {
        return Err(MantaError::Driver(format!("object not found: {o}")));
    }

    let mut objects = Vec::with_capacity(table_rows.len());
    for (table_name, designated_ts) in table_rows {
        let cols_sql = questdb_table_columns_sql(&table_name);
        let col_msgs = client.simple_query(&cols_sql).await.map_err(pg_err)?;
        let mut raw_cols = Vec::new();
        for msg in &col_msgs {
            if let SimpleQueryMessage::Row(r) = msg {
                let col_name = r.get(0).unwrap_or_default().to_string();
                let col_type = r.get(1).unwrap_or_default().to_string();
                let indexed = parse_pg_bool_text(r.get(2));
                let designated = parse_pg_bool_text(r.get(3))
                    || designated_ts.as_deref() == Some(col_name.as_str());
                if !col_name.is_empty() {
                    raw_cols.push((col_name, col_type, indexed, designated));
                }
            }
        }
        let (columns, indexes) = parse_questdb_columns(&raw_cols);
        objects.push(ObjectSchema {
            name: table_name,
            schema: None,
            kind: "table".to_string(),
            columns,
            indexes,
            foreign_keys: Vec::new(),
        });
    }
    Ok(SchemaSummary {
        database: database.to_string(),
        objects,
    })
}

async fn questdb_exec_batch(
    client: &Client,
    table: &str,
    columns: &[String],
    rows: &[ImportedRow],
) -> Result<()> {
    let row_slices: Vec<&[Value]> = rows.iter().map(|r| r.values.as_slice()).collect();
    let sql = build_questdb_batch_insert_sql(table, columns, &row_slices)?;
    client.simple_query(&sql).await.map_err(pg_err)?;
    Ok(())
}

async fn pg_exec_batch(
    client: &Client,
    engine: EngineKind,
    schema: Option<&str>,
    table: &str,
    columns: &[String],
    rows: &[ImportedRow],
    cached: &mut Option<(usize, tokio_postgres::Statement)>,
) -> Result<()> {
    let stmt = match cached {
        Some((n, s)) if *n == rows.len() => s,
        _ => {
            let sql = build_batch_insert_sql_in(engine, schema, table, columns, rows.len())?;
            let prepared = client.prepare(&sql).await.map_err(pg_err)?;
            *cached = Some((rows.len(), prepared));
            &cached.as_ref().expect("just set").1
        }
    };
    let params: Vec<PgText<'_>> = rows
        .iter()
        .flat_map(|r| r.values.iter().map(PgText))
        .collect();
    let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
    client.execute(stmt, &refs).await.map_err(pg_err)?;
    Ok(())
}

async fn pg_exec_one(
    client: &Client,
    stmt: &tokio_postgres::Statement,
    row: &ImportedRow,
) -> Result<()> {
    let params: Vec<PgText<'_>> = row.values.iter().map(PgText).collect();
    let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
    client.execute(stmt, &refs).await.map_err(pg_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_tgtype_after_insert_update_row() {
        assert_eq!(
            decode_tgtype(1 | 4 | 16),
            ("AFTER", "INSERT OR UPDATE".to_string(), "ROW")
        );
        assert_eq!(
            decode_tgtype(2 | 8),
            ("BEFORE", "DELETE".to_string(), "STATEMENT")
        );
        assert_eq!(
            decode_tgtype(64 | 1 | 4),
            ("INSTEAD OF", "INSERT".to_string(), "ROW")
        );
    }

    #[test]
    fn compose_sequence_ddl_basic() {
        assert_eq!(
            compose_sequence_ddl("public", "s", "bigint", 1, 1, 1, i64::MAX, false),
            r#"CREATE SEQUENCE "public"."s" AS bigint INCREMENT BY 1 MINVALUE 1 MAXVALUE 9223372036854775807 START WITH 1 NO CYCLE;"#
        );
    }

    #[test]
    fn open_transaction_probe_never_errors_on_idle_sessions() {
        // A plain SELECT is legal in and out of a transaction block, unlike SAVEPOINT (25P01).
        for flavor in [
            PostgresFlavor::Postgres,
            PostgresFlavor::Redshift,
            PostgresFlavor::QuestDb,
        ] {
            if let Some(probe) = open_transaction_probe_sql(flavor) {
                assert!(probe.starts_with("SELECT "));
                assert!(!probe.to_ascii_uppercase().contains("SAVEPOINT"));
            }
        }
    }

    #[test]
    fn probe_result_is_parsed_strictly() {
        assert!(probe_says_open(Some("t")).unwrap());
        assert!(!probe_says_open(Some("f")).unwrap());
        assert!(probe_says_open(None).is_err());
        assert!(probe_says_open(Some("true")).is_err());
    }

    #[test]
    fn redshift_flavor_read_reset_omits_pg_advisory_unlock_and_schema_query_avoids_attgenerated() {
        let rs_reset = read_reset_statements(PostgresFlavor::Redshift);
        assert_eq!(rs_reset, &["ROLLBACK"]);
        assert!(
            !rs_reset
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("pg_advisory_unlock_all")),
            "Redshift read reset must not call pg_advisory_unlock_all: {rs_reset:?}"
        );

        let pg_reset = read_reset_statements(PostgresFlavor::Postgres);
        assert!(
            pg_reset
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("pg_advisory_unlock_all")),
            "Postgres read reset must preserve pg_advisory_unlock_all: {pg_reset:?}"
        );

        let recycling = pool_recycling_method(PostgresFlavor::Redshift);
        let recycle_sql = recycling.query().unwrap_or("");
        assert!(!recycle_sql.contains("pg_advisory_unlock_all"));
        assert!(!recycle_sql.contains("UNLISTEN"));
        assert!(!recycle_sql.contains("DISCARD"));

        let cols_sql = columns_sql(PostgresFlavor::Redshift, &[101, 202]).unwrap();
        assert!(!cols_sql.contains("attgenerated"));
        assert!(!cols_sql.contains("attidentity"));
        assert!(!cols_sql.contains("pg_enum"));
        assert!(!cols_sql.contains("ARRAY("));
        assert!(!cols_sql.contains("ANY("));
        assert!(cols_sql.contains("pg_attribute"));
        assert!(cols_sql.contains("101, 202"));

        let probe_sql = open_transaction_probe_sql(PostgresFlavor::Redshift).unwrap();
        assert!(!probe_sql.contains("statement_timestamp"));
        assert!(!probe_sql.to_ascii_uppercase().contains("SAVEPOINT"));

        assert!(list_triggers_sql(PostgresFlavor::Redshift).is_none());
        assert!(list_sequences_sql(PostgresFlavor::Redshift).is_none());
        let fn_sql = list_functions_sql(PostgresFlavor::Redshift).unwrap();
        assert!(!fn_sql.contains("prokind"));
        assert!(!fn_sql.contains("relispartition"));

        let rs_caps = PostgresFlavor::Redshift.capabilities();
        assert!(rs_caps.supports_schemas);
        assert!(rs_caps.supports_transactions);
        assert!(rs_caps.supports_explain);
        assert!(rs_caps.supports_cancel);
        assert!(!rs_caps.supports_inline_edit);
        assert!(rs_caps.supports_pagination);

        let pg_caps = PostgresFlavor::Postgres.capabilities();
        assert!(pg_caps.supports_inline_edit);

        // Cursor & origin helpers avoid SAVEPOINT / NO SCROLL / array ANY($1) on Redshift.
        let rs_decl = declare_cursor_sql(PostgresFlavor::Redshift, "SELECT * FROM sales").unwrap();
        assert!(!rs_decl.contains("NO SCROLL"));
        assert!(declare_cursor_sql(PostgresFlavor::Redshift, "EXPLAIN SELECT 1").is_none());
        let rs_close = close_cursor_sql(PostgresFlavor::Redshift).unwrap();
        assert!(!rs_close.contains("SAVEPOINT"));
        let rs_orig = attach_origins_sql(PostgresFlavor::Redshift, &[10, 20]).unwrap();
        assert!(!rs_orig.contains("ANY("));
        assert!(rs_orig.contains("IN (10, 20)"));

        // Layer 2 classifier guard on Redshift read path.
        assert!(validate_read_query(PostgresFlavor::Redshift, EngineKind::Redshift, "SELECT 1").is_ok());
        assert!(matches!(
            validate_read_query(
                PostgresFlavor::Redshift,
                EngineKind::Redshift,
                "UNLOAD ('select 1') TO 's3://b/k'"
            ),
            Err(MantaError::QueryRejected(_))
        ));
        assert!(matches!(
            validate_read_query(
                PostgresFlavor::Redshift,
                EngineKind::Redshift,
                "SELECT pg_terminate_backend(1)"
            ),
            Err(MantaError::QueryRejected(_))
        ));
        assert!(matches!(
            validate_read_query(
                PostgresFlavor::Redshift,
                EngineKind::Redshift,
                "SELECT 1; SELECT 2"
            ),
            Err(MantaError::QueryRejected(_))
        ));
        assert!(matches!(
            validate_read_query(PostgresFlavor::Redshift, EngineKind::Redshift, ""),
            Err(MantaError::QueryRejected(_))
        ));
    }

    #[test]
    fn redshift_flavor_iam_activation_respects_engine_options_and_aws_iam_fallback() {
        use manta_core::connection::{AwsIamAuthConfig, EngineOptions, EnvTag, RedshiftAuthMode};

        let mut cfg = ConnectionConfig::new("rs", EngineKind::Redshift, EnvTag::Prod);
        cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: Some("prod-rs".into()),
            workgroup: None,
        });
        assert!(should_resolve_redshift_iam(
            PostgresFlavor::Redshift,
            &cfg,
            &ResolvedSecrets::default()
        ));
        assert!(!should_resolve_redshift_iam(
            PostgresFlavor::Postgres,
            &cfg,
            &ResolvedSecrets::default()
        ));

        // Password mode with cluster_id and empty password still activates IAM fallback.
        cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::Password,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: Some("prod-rs".into()),
            workgroup: None,
        });
        assert!(should_resolve_redshift_iam(
            PostgresFlavor::Redshift,
            &cfg,
            &ResolvedSecrets::default()
        ));

        // Blank/whitespace cluster_id or workgroup in Password mode must NOT trigger IAM auth.
        cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::Password,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: Some("   ".into()),
            workgroup: Some("".into()),
        });
        assert!(!should_resolve_redshift_iam(
            PostgresFlavor::Redshift,
            &cfg,
            &ResolvedSecrets::default()
        ));

        // Password mode with non-empty password uses password auth.
        cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::Password,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: Some("prod-rs".into()),
            workgroup: None,
        });
        let with_pw = ResolvedSecrets {
            password: Some("secret-pw".into()),
            ..Default::default()
        };
        assert!(!should_resolve_redshift_iam(
            PostgresFlavor::Redshift,
            &cfg,
            &with_pw
        ));

        // Hand-crafted config without engine_options falls back to cfg.aws_iam when password is empty.
        let mut legacy = ConnectionConfig::new("rs-legacy", EngineKind::Redshift, EnvTag::Prod);
        legacy.aws_iam = Some(AwsIamAuthConfig {
            region: "us-west-2".into(),
            profile: None,
        });
        assert!(should_resolve_redshift_iam(
            PostgresFlavor::Redshift,
            &legacy,
            &ResolvedSecrets::default()
        ));
        assert!(!should_resolve_redshift_iam(
            PostgresFlavor::Redshift,
            &legacy,
            &with_pw
        ));
    }

    #[tokio::test]
    async fn redshift_stream_read_rejects_multi_statement_and_side_effecting_queries() {
        let driver = PostgresDriver {
            engine: EngineKind::Redshift,
            flavor: PostgresFlavor::Redshift,
            base: tokio_postgres::Config::new(),
            tls: Tls::None,
            default_db: "dev".into(),
            pools: Mutex::new(HashMap::new()),
            execs: Arc::new(Executions::default()),
            cancel_target: ("127.0.0.1".into(), "127.0.0.1".into(), 5439),
            tunnel: Mutex::new(None),
            closed: std::sync::atomic::AtomicBool::new(false),
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        assert!(matches!(
            driver
                .stream_read("dev", ReadSource::Query("SELECT 1; SELECT 2".into()), 10, tx.clone())
                .await,
            Err(MantaError::QueryRejected(_))
        ));
        assert!(matches!(
            driver
                .stream_read(
                    "dev",
                    ReadSource::Query("SELECT pg_terminate_backend(1)".into()),
                    10,
                    tx,
                )
                .await,
            Err(MantaError::QueryRejected(_))
        ));
    }

    #[test]
    fn questdb_flavor_maps_table_columns_metadata_and_rejects_multi_statement_reads() {
        let caps = PostgresFlavor::QuestDb.capabilities();
        assert_eq!(caps.data_model, DataModel::Tabular);
        assert!(!caps.supports_schemas);
        assert!(!caps.supports_transactions);
        assert!(caps.supports_explain);
        assert!(!caps.supports_cancel);
        assert!(!caps.supports_inline_edit);
        assert!(caps.supports_pagination);

        assert_eq!(read_reset_statements(PostgresFlavor::QuestDb), &[] as &[&str]);
        let recycling = pool_recycling_method(PostgresFlavor::QuestDb);
        assert_eq!(recycling.query(), Some("SELECT 1"));
        assert!(open_transaction_probe_sql(PostgresFlavor::QuestDb).is_none());
        assert!(declare_cursor_sql(PostgresFlavor::QuestDb, "SELECT * FROM trades").is_none());
        assert!(close_cursor_sql(PostgresFlavor::QuestDb).is_none());
        assert!(list_triggers_sql(PostgresFlavor::QuestDb).is_none());
        assert!(list_sequences_sql(PostgresFlavor::QuestDb).is_none());
        assert!(list_functions_sql(PostgresFlavor::QuestDb).is_none());

        assert_eq!(
            questdb_tables_sql(None),
            "SELECT table_name, designatedTimestamp, partitionBy FROM tables() ORDER BY table_name"
        );
        assert_eq!(
            questdb_tables_sql(Some("o'hare")),
            "SELECT table_name, designatedTimestamp, partitionBy FROM tables() WHERE table_name = 'o''hare' ORDER BY table_name"
        );
        assert_eq!(
            questdb_table_columns_sql("trades'; DROP TABLE x; --"),
            "SELECT \"column\", type, indexed, designated FROM table_columns('trades''; DROP TABLE x; --')"
        );

        let (cols, idxs) = parse_questdb_columns(&[
            ("ts".into(), "TIMESTAMP".into(), false, true),
            ("sym".into(), "SYMBOL".into(), true, false),
            ("qty".into(), "LONG".into(), false, false),
            ("price".into(), "DOUBLE".into(), false, false),
        ]);
        assert_eq!(cols.len(), 4);
        assert_eq!(cols[0].name, "ts");
        assert_eq!(cols[0].data_type, "TIMESTAMP");
        assert!(!cols[0].nullable);
        assert!(!cols[0].is_primary_key);
        assert_eq!(cols[1].name, "sym");
        assert_eq!(cols[1].data_type, "SYMBOL");
        assert!(cols[1].nullable);
        assert_eq!(cols[2].data_type, "LONG");
        assert_eq!(cols[3].data_type, "DOUBLE");
        assert_eq!(idxs.len(), 1);
        assert_eq!(idxs[0].columns, vec!["sym".to_string()]);
        assert!(idxs[0].is_immutable);

        for ok_sql in [
            "SELECT 1",
            "SHOW TABLES",
            "SELECT * FROM table_columns('trades')",
            "EXPLAIN SELECT * FROM trades",
        ] {
            assert!(
                validate_read_query(PostgresFlavor::QuestDb, EngineKind::QuestDb, ok_sql).is_ok(),
                "expected QuestDb read to pass: {ok_sql}"
            );
        }
        for bad_sql in [
            "BACKUP DATABASE",
            "COPY trades FROM '/tmp/x.csv'",
            "SELECT backup()",
            "SELECT copy('trades')",
            "SELECT 1; SELECT 2",
            "INSERT INTO trades VALUES ('a')",
            "",
        ] {
            assert!(
                matches!(
                    validate_read_query(PostgresFlavor::QuestDb, EngineKind::QuestDb, bad_sql),
                    Err(MantaError::QueryRejected(_))
                ),
                "expected QuestDb read guard to reject: {bad_sql}"
            );
        }
    }

    #[test]
    fn questdb_flavor_page_sql_and_text_literal_builders() {
        let req0 = PageRequest {
            object: "trades".into(),
            limit: 50,
            offset: 0,
            sort: vec![manta_core::driver::SortSpec {
                column: "ts".into(),
                direction: manta_core::driver::SortDirection::Desc,
            }],
            filter: Some("sym = 'BTC'".into()),
            include_row_id: true,
            ..Default::default()
        };
        let (page0, count0) =
            build_page_sql_for_flavor(PostgresFlavor::QuestDb, EngineKind::QuestDb, None, &req0);
        assert_eq!(
            page0,
            "SELECT * FROM \"trades\" WHERE (sym = 'BTC') ORDER BY \"ts\" DESC LIMIT 50"
        );
        assert_eq!(
            count0,
            "SELECT COUNT(*) FROM \"trades\" WHERE (sym = 'BTC')"
        );

        let req_off = PageRequest {
            offset: 100,
            ..req0
        };
        let (page_off, _) = build_page_sql_for_flavor(
            PostgresFlavor::QuestDb,
            EngineKind::QuestDb,
            Some("ignored_schema"),
            &req_off,
        );
        assert_eq!(
            page_off,
            "SELECT * FROM \"trades\" WHERE (sym = 'BTC') ORDER BY \"ts\" DESC LIMIT 100, 150"
        );
        assert!(!page_off.contains("OFFSET"));

        let cols = vec!["sym".into(), "price".into(), "ok".into()];
        let row1 = vec![
            Value::Text("O'Reilly".into()),
            Value::Float(12.5),
            Value::Bool(true),
        ];
        let row2 = vec![
            Value::Null,
            Value::Float(f64::NAN),
            Value::Bool(false),
        ];
        let sql = build_questdb_batch_insert_sql("trades", &cols, &[&row1, &row2]).unwrap();
        assert_eq!(
            sql,
            "INSERT INTO \"trades\" (\"sym\", \"price\", \"ok\") VALUES ('O''Reilly', 12.5, true), (NULL, NULL, false)"
        );

        let bad_row = vec![Value::Text("bad\0nul".into()), Value::Int(1), Value::Bool(true)];
        assert!(matches!(
            build_questdb_batch_insert_sql("trades", &cols, &[&bad_row]),
            Err(MantaError::QueryRejected(_))
        ));
    }

    #[tokio::test]
    async fn questdb_flavor_rejects_unsupported_writes_and_unsafe_reads() {
        let driver = PostgresDriver {
            engine: EngineKind::QuestDb,
            flavor: PostgresFlavor::QuestDb,
            base: tokio_postgres::Config::new(),
            tls: Tls::None,
            default_db: "qdb".into(),
            pools: Mutex::new(HashMap::new()),
            execs: Arc::new(Executions::default()),
            cancel_target: ("127.0.0.1".into(), "127.0.0.1".into(), 8812),
            tunnel: Mutex::new(None),
            closed: std::sync::atomic::AtomicBool::new(false),
        };

        assert_eq!(driver.list_databases().await.unwrap(), vec!["qdb"]);
        assert!(driver.list_routines("qdb").await.unwrap().is_empty());
        assert!(driver.view_definition("qdb", None, "v").await.unwrap().is_none());
        assert!(driver.referencing_keys("qdb", "trades").await.unwrap().is_empty());

        let edit = CellEdit {
            primary_key: vec![("id".into(), Value::Int(1))],
            column: "price".into(),
            new_value: Value::Float(2.0),
            extra_sets: vec![],
            limit_one: false,
            unset_columns: Vec::new(),
        };
        assert!(matches!(
            driver.apply_edits("qdb", "trades", std::slice::from_ref(&edit)).await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            driver
                .apply_mutations("qdb", "trades", &[RowMutation::Update(edit)])
                .await,
            Err(MantaError::Unsupported(_))
        ));

        for bad_read in [
            "BACKUP DATABASE",
            "COPY trades FROM '/tmp/x'",
            "SELECT backup()",
            "SELECT copy('trades')",
            "SELECT 1; SELECT 2",
        ] {
            assert!(
                matches!(
                    driver.execute_read("qdb", bad_read, None).await,
                    Err(MantaError::QueryRejected(_))
                ),
                "execute_read must reject: {bad_read}"
            );
            let (tx, _rx) = tokio::sync::mpsc::channel(4);
            assert!(
                matches!(
                    driver
                        .stream_read("qdb", ReadSource::Query(bad_read.into()), 10, tx)
                        .await,
                    Err(MantaError::QueryRejected(_))
                ),
                "stream_read must reject: {bad_read}"
            );
        }

        let (imp_tx, imp_rx) = tokio::sync::mpsc::channel(1);
        let (prog_tx, _prog_rx) = tokio::sync::mpsc::channel(1);
        drop(imp_tx);
        assert!(matches!(
            driver
                .import_rows(
                    "qdb",
                    RowImportPlan {
                        create_table_sql: None,
                        target_table: "trades".into(),
                        columns: vec!["sym".into()],
                        single_transaction: true,
                        on_error: RowErrorPolicy::StopKeep,
                    },
                    imp_rx,
                    prog_tx,
                )
                .await,
            Err(MantaError::Unsupported(_))
        ));

        let (imp_tx, imp_rx) = tokio::sync::mpsc::channel(1);
        let (prog_tx, _prog_rx) = tokio::sync::mpsc::channel(1);
        drop(imp_tx);
        assert!(matches!(
            driver
                .import_rows(
                    "qdb",
                    RowImportPlan {
                        create_table_sql: None,
                        target_table: "trades".into(),
                        columns: vec!["sym".into()],
                        single_transaction: false,
                        on_error: RowErrorPolicy::Rollback,
                    },
                    imp_rx,
                    prog_tx,
                )
                .await,
            Err(MantaError::Unsupported(_))
        ));

        assert!(matches!(
            driver
                .execute_script("qdb", &["INSERT INTO trades VALUES ('a')".into()], true, None)
                .await,
            Err(MantaError::Unsupported(_))
        ));

        let (sql_tx, sql_rx) = tokio::sync::mpsc::channel(1);
        let (sql_prog_tx, _sql_prog_rx) = tokio::sync::mpsc::channel(1);
        drop(sql_tx);
        assert!(matches!(
            driver
                .import_sql("qdb", true, false, sql_rx, sql_prog_tx)
                .await,
            Err(MantaError::Unsupported(_))
        ));
    }

    #[cfg(feature = "questdb")]
    mod mock_questdb_pgwire {
        use super::*;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        fn push_frame(out: &mut Vec<u8>, tag: u8, body: &[u8]) {
            out.push(tag);
            out.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
            out.extend_from_slice(body);
        }

        fn frame_auth_ok() -> Vec<u8> {
            let mut out = Vec::new();
            push_frame(&mut out, b'R', &0i32.to_be_bytes());
            out
        }

        fn frame_param_status(k: &str, v: &str) -> Vec<u8> {
            let mut body = Vec::new();
            body.extend_from_slice(k.as_bytes());
            body.push(0);
            body.extend_from_slice(v.as_bytes());
            body.push(0);
            let mut out = Vec::new();
            push_frame(&mut out, b'S', &body);
            out
        }

        fn frame_backend_key(pid: i32, secret: i32) -> Vec<u8> {
            let mut body = Vec::new();
            body.extend_from_slice(&pid.to_be_bytes());
            body.extend_from_slice(&secret.to_be_bytes());
            let mut out = Vec::new();
            push_frame(&mut out, b'K', &body);
            out
        }

        fn frame_ready() -> Vec<u8> {
            let mut out = Vec::new();
            push_frame(&mut out, b'Z', b"I");
            out
        }

        fn frame_row_desc(cols: &[(&str, u32)]) -> Vec<u8> {
            let mut body = Vec::new();
            body.extend_from_slice(&(cols.len() as i16).to_be_bytes());
            for (name, oid) in cols {
                body.extend_from_slice(name.as_bytes());
                body.push(0);
                body.extend_from_slice(&0i32.to_be_bytes()); // table oid
                body.extend_from_slice(&0i16.to_be_bytes()); // col attr
                body.extend_from_slice(&oid.to_be_bytes()); // type oid
                body.extend_from_slice(&(-1i16).to_be_bytes()); // type len
                body.extend_from_slice(&(-1i32).to_be_bytes()); // type mod
                body.extend_from_slice(&0i16.to_be_bytes()); // text format
            }
            let mut out = Vec::new();
            push_frame(&mut out, b'T', &body);
            out
        }

        fn frame_data_row(vals: &[Option<&str>]) -> Vec<u8> {
            let mut body = Vec::new();
            body.extend_from_slice(&(vals.len() as i16).to_be_bytes());
            for val in vals {
                match val {
                    None => body.extend_from_slice(&(-1i32).to_be_bytes()),
                    Some(s) => {
                        body.extend_from_slice(&(s.len() as i32).to_be_bytes());
                        body.extend_from_slice(s.as_bytes());
                    }
                }
            }
            let mut out = Vec::new();
            push_frame(&mut out, b'D', &body);
            out
        }

        fn frame_cmd_complete(tag: &str) -> Vec<u8> {
            let mut body = Vec::from(tag.as_bytes());
            body.push(0);
            let mut out = Vec::new();
            push_frame(&mut out, b'C', &body);
            out
        }

        fn frame_error(code: &str, msg: &str) -> Vec<u8> {
            let mut body = Vec::new();
            body.push(b'S');
            body.extend_from_slice(b"ERROR\0");
            body.push(b'C');
            body.extend_from_slice(code.as_bytes());
            body.push(0);
            body.push(b'M');
            body.extend_from_slice(msg.as_bytes());
            body.push(0);
            body.push(0);
            let mut out = Vec::new();
            push_frame(&mut out, b'E', &body);
            out
        }

        fn read_cstr(buf: &[u8]) -> (&str, &[u8]) {
            let pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let s = std::str::from_utf8(&buf[..pos]).unwrap_or("");
            let rest = if pos < buf.len() { &buf[pos + 1..] } else { &[] };
            (s, rest)
        }

        async fn spawn_mock_questdb() -> (
            u16,
            Arc<Mutex<Vec<HashMap<String, String>>>>,
            Arc<Mutex<Vec<String>>>,
            tokio::task::JoinHandle<()>,
        ) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let startups: Arc<Mutex<Vec<HashMap<String, String>>>> = Arc::default();
            let queries: Arc<Mutex<Vec<String>>> = Arc::default();
            let s_log = startups.clone();
            let q_log = queries.clone();

            let handle = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    let s_log = s_log.clone();
                    let q_log = q_log.clone();
                    tokio::spawn(async move {
                        let mut len_buf = [0u8; 4];
                        if sock.read_exact(&mut len_buf).await.is_err() {
                            return;
                        }
                        let len = i32::from_be_bytes(len_buf) as usize;
                        if len < 8 {
                            return;
                        }
                        let mut body = vec![0u8; len - 4];
                        if sock.read_exact(&mut body).await.is_err() {
                            return;
                        }
                        // Handle SSLRequest if sent.
                        if body.len() >= 4
                            && i32::from_be_bytes(body[0..4].try_into().unwrap()) == 80877103
                        {
                            let _ = sock.write_all(b"N").await;
                            if sock.read_exact(&mut len_buf).await.is_err() {
                                return;
                            }
                            let len2 = i32::from_be_bytes(len_buf) as usize;
                            body = vec![0u8; len2 - 4];
                            if sock.read_exact(&mut body).await.is_err() {
                                return;
                            }
                        }
                        let mut params = HashMap::new();
                        let mut rest = &body[4..];
                        while !rest.is_empty() && rest[0] != 0 {
                            let (k, r1) = read_cstr(rest);
                            let (v, r2) = read_cstr(r1);
                            params.insert(k.to_string(), v.to_string());
                            rest = r2;
                        }
                        s_log.lock().unwrap().push(params);

                        let mut greeting = Vec::new();
                        greeting.extend_from_slice(&frame_auth_ok());
                        greeting.extend_from_slice(&frame_param_status("server_version", "12.0"));
                        greeting.extend_from_slice(&frame_backend_key(1, 1));
                        greeting.extend_from_slice(&frame_ready());
                        if sock.write_all(&greeting).await.is_err() {
                            return;
                        }

                        let mut prepared_sqls: HashMap<String, String> = HashMap::new();
                        loop {
                            let mut hdr = [0u8; 5];
                            if sock.read_exact(&mut hdr).await.is_err() {
                                break;
                            }
                            let tag = hdr[0];
                            let msg_len = i32::from_be_bytes(hdr[1..5].try_into().unwrap()) as usize;
                            if msg_len < 4 {
                                break;
                            }
                            let mut payload = vec![0u8; msg_len - 4];
                            if sock.read_exact(&mut payload).await.is_err() {
                                break;
                            }

                            match tag {
                                b'X' => break,
                                b'P' => {
                                    let (stmt_name, r1) = read_cstr(&payload);
                                    let (sql, _) = read_cstr(r1);
                                    q_log.lock().unwrap().push(format!("PREPARE:{sql}"));
                                    prepared_sqls.insert(stmt_name.to_string(), sql.to_string());
                                    if sql.contains("SHOW TABLES") {
                                        let mut resp = Vec::new();
                                        resp.extend_from_slice(&frame_error(
                                            "42601",
                                            "SHOW TABLES cannot be prepared",
                                        ));
                                        let _ = sock.write_all(&resp).await;
                                    } else {
                                        let mut resp = Vec::new();
                                        push_frame(&mut resp, b'1', &[]);
                                        let _ = sock.write_all(&resp).await;
                                    }
                                }
                                b'D' => {
                                    let name = if payload.len() > 1 {
                                        read_cstr(&payload[1..]).0.to_string()
                                    } else {
                                        String::new()
                                    };
                                    let sql = prepared_sqls
                                        .get(&name)
                                        .cloned()
                                        .unwrap_or_default();
                                    if sql.contains("SHOW TABLES") {
                                        // Error already emitted on Parse.
                                        continue;
                                    }
                                    let mut resp = Vec::new();
                                    push_frame(&mut resp, b't', &0i16.to_be_bytes());
                                    if sql.contains("unknown_oid_table") {
                                        // Non-standard OID triggers pg_catalog.pg_range probe in tokio-postgres.
                                        resp.extend_from_slice(&frame_row_desc(&[(
                                            "val", 99_999,
                                        )]));
                                    } else if sql.contains("SELECT COUNT(*)") {
                                        resp.extend_from_slice(&frame_row_desc(&[("count", 20)]));
                                    } else if sql.contains("trades") {
                                        resp.extend_from_slice(&frame_row_desc(&[
                                            ("ts", 1114),
                                            ("sym", 1043),
                                            ("qty", 20),
                                            ("price", 701),
                                            ("uid", 2950),
                                            ("ok", 16),
                                        ]));
                                    } else {
                                        resp.extend_from_slice(&frame_row_desc(&[("x", 23)]));
                                    }
                                    let _ = sock.write_all(&resp).await;
                                }
                                b'C' => {
                                    let mut resp = Vec::new();
                                    push_frame(&mut resp, b'3', &[]);
                                    let _ = sock.write_all(&resp).await;
                                }
                                b'S' => {
                                    let _ = sock.write_all(&frame_ready()).await;
                                }
                                b'Q' => {
                                    let (sql, _) = read_cstr(&payload);
                                    q_log.lock().unwrap().push(sql.to_string());
                                    let mut resp = Vec::new();
                                    if sql == "SELECT 1" {
                                        resp.extend_from_slice(&frame_row_desc(&[("?column?", 23)]));
                                        resp.extend_from_slice(&frame_data_row(&[Some("1")]));
                                        resp.extend_from_slice(&frame_cmd_complete("SELECT 1"));
                                    } else if sql.contains("pg_catalog.pg_type") {
                                        resp.extend_from_slice(&frame_error(
                                            "42P01",
                                            "table does not exist [table=pg_catalog.pg_range]",
                                        ));
                                    } else if sql.contains("FROM tables()") {
                                        resp.extend_from_slice(&frame_row_desc(&[
                                            ("table_name", 1043),
                                            ("designatedTimestamp", 1043),
                                            ("partitionBy", 1043),
                                        ]));
                                        if sql.contains("WHERE table_name = 'missing'") {
                                            resp.extend_from_slice(&frame_cmd_complete("SELECT 0"));
                                        } else if sql.contains("WHERE table_name = 'o''hare'") {
                                            resp.extend_from_slice(&frame_data_row(&[
                                                Some("o'hare"),
                                                None,
                                                Some("NONE"),
                                            ]));
                                            resp.extend_from_slice(&frame_cmd_complete("SELECT 1"));
                                        } else {
                                            resp.extend_from_slice(&frame_data_row(&[
                                                Some("trades"),
                                                Some("ts"),
                                                Some("DAY"),
                                            ]));
                                            resp.extend_from_slice(&frame_cmd_complete("SELECT 1"));
                                        }
                                    } else if sql.contains("table_columns('trades')") {
                                        resp.extend_from_slice(&frame_row_desc(&[
                                            ("column", 1043),
                                            ("type", 1043),
                                            ("indexed", 16),
                                            ("designated", 16),
                                        ]));
                                        resp.extend_from_slice(&frame_data_row(&[
                                            Some("ts"),
                                            Some("TIMESTAMP"),
                                            Some("f"),
                                            Some("t"),
                                        ]));
                                        resp.extend_from_slice(&frame_data_row(&[
                                            Some("sym"),
                                            Some("SYMBOL"),
                                            Some("t"),
                                            Some("f"),
                                        ]));
                                        resp.extend_from_slice(&frame_data_row(&[
                                            Some("qty"),
                                            Some("LONG"),
                                            Some("f"),
                                            Some("f"),
                                        ]));
                                        resp.extend_from_slice(&frame_data_row(&[
                                            Some("price"),
                                            Some("DOUBLE"),
                                            Some("f"),
                                            Some("f"),
                                        ]));
                                        resp.extend_from_slice(&frame_cmd_complete("SELECT 4"));
                                    } else if sql.contains("table_columns('o''hare')") {
                                        resp.extend_from_slice(&frame_row_desc(&[
                                            ("column", 1043),
                                            ("type", 1043),
                                            ("indexed", 16),
                                            ("designated", 16),
                                        ]));
                                        resp.extend_from_slice(&frame_data_row(&[
                                            Some("x"),
                                            Some("INT"),
                                            Some("f"),
                                            Some("f"),
                                        ]));
                                        resp.extend_from_slice(&frame_cmd_complete("SELECT 1"));
                                    } else if sql == "SHOW TABLES" {
                                        resp.extend_from_slice(&frame_row_desc(&[(
                                            "table_name", 1043,
                                        )]));
                                        resp.extend_from_slice(&frame_data_row(&[Some("trades")]));
                                        resp.extend_from_slice(&frame_cmd_complete("SELECT 1"));
                                    } else if sql.contains("unknown_oid_table") {
                                        resp.extend_from_slice(&frame_row_desc(&[("val", 99_999)]));
                                        resp.extend_from_slice(&frame_data_row(&[Some(
                                            "0xdeadbeef1234",
                                        )]));
                                        resp.extend_from_slice(&frame_cmd_complete("SELECT 1"));
                                    } else if sql.contains("SELECT COUNT(*)") {
                                        resp.extend_from_slice(&frame_row_desc(&[("count", 20)]));
                                        resp.extend_from_slice(&frame_data_row(&[Some("3")]));
                                        resp.extend_from_slice(&frame_cmd_complete("SELECT 1"));
                                    } else if sql.contains("trades") && sql.starts_with("SELECT") {
                                        resp.extend_from_slice(&frame_row_desc(&[
                                            ("ts", 1114),
                                            ("sym", 1043),
                                            ("qty", 20),
                                            ("price", 701),
                                            ("uid", 2950),
                                            ("ok", 16),
                                        ]));
                                        resp.extend_from_slice(&frame_data_row(&[
                                            Some("2026-12-17T00:00:00.000000Z"),
                                            Some("BTC-USD"),
                                            Some("10"),
                                            Some("99.5"),
                                            Some("550e8400-e29b-41d4-a716-446655440000"),
                                            Some("t"),
                                        ]));
                                        resp.extend_from_slice(&frame_data_row(&[
                                            Some("2026-12-17T00:00:01.000000Z"),
                                            Some("ETH-USD"),
                                            Some("20"),
                                            Some("3.25"),
                                            None,
                                            Some("f"),
                                        ]));
                                        resp.extend_from_slice(&frame_data_row(&[
                                            Some("2026-12-17T00:00:02.000000Z"),
                                            Some("SOL-USD"),
                                            Some("30"),
                                            Some("1.5"),
                                            Some("550e8400-e29b-41d4-a716-446655440001"),
                                            Some("t"),
                                        ]));
                                        resp.extend_from_slice(&frame_cmd_complete("SELECT 3"));
                                    } else if sql.starts_with("INSERT INTO") {
                                        if sql.contains("'bad'") {
                                            resp.extend_from_slice(&frame_error(
                                                "22P02",
                                                "invalid row value",
                                            ));
                                        } else {
                                            resp.extend_from_slice(&frame_cmd_complete("INSERT 0 1"));
                                        }
                                    } else if sql.contains("FAIL_STMT") {
                                        resp.extend_from_slice(&frame_error(
                                            "42000",
                                            "statement failed",
                                        ));
                                    } else {
                                        resp.extend_from_slice(&frame_cmd_complete("SELECT 0"));
                                    }
                                    resp.extend_from_slice(&frame_ready());
                                    let _ = sock.write_all(&resp).await;
                                }
                                _ => {
                                    let mut resp = Vec::new();
                                    resp.extend_from_slice(&frame_error(
                                        "0A000",
                                        "unsupported protocol op",
                                    ));
                                    resp.extend_from_slice(&frame_ready());
                                    let _ = sock.write_all(&resp).await;
                                }
                            }
                        }
                    });
                }
            });
            (port, startups, queries, handle)
        }

        #[tokio::test]
        async fn questdb_wire_protocol_e2e_against_mock_pgwire() {
            let (port, startups, queries, handle) = spawn_mock_questdb().await;
            let mut cfg = ConnectionConfig::new(
                "qd-mock",
                EngineKind::QuestDb,
                manta_core::connection::EnvTag::Local,
            );
            cfg.host = Some("127.0.0.1".into());
            cfg.port = Some(port);
            let ssh = Arc::new(SshTunnelManager::new(
                Vec::new(),
                std::env::temp_dir().join("manta-qd-mock-kh"),
            ));
            let drv = PostgresDriver::connect(&cfg, &ResolvedSecrets::default(), ssh)
                .await
                .unwrap();

            assert_eq!(drv.engine(), EngineKind::QuestDb);
            assert_eq!(drv.list_databases().await.unwrap(), vec!["qdb"]);

            let startup_list = startups.lock().unwrap().clone();
            assert!(!startup_list.is_empty());
            assert_eq!(startup_list[0].get("user").map(String::as_str), Some("admin"));
            assert_eq!(
                startup_list[0].get("database").map(String::as_str),
                Some("qdb")
            );
            assert!(!startup_list[0].contains_key("application_name"));

            // get_schema with tables() + table_columns('...') and single-quote escaping
            let schema = drv.get_schema("", None).await.unwrap();
            assert_eq!(schema.database, "qdb");
            assert_eq!(schema.objects.len(), 1);
            assert_eq!(schema.objects[0].name, "trades");
            assert_eq!(schema.objects[0].schema, None);
            assert_eq!(schema.objects[0].columns.len(), 4);
            assert!(!schema.objects[0].columns[0].nullable); // designated timestamp
            assert_eq!(schema.objects[0].indexes.len(), 1);
            assert_eq!(schema.objects[0].indexes[0].columns, vec!["sym".to_string()]);

            let quoted = drv.get_schema("qdb", Some("o'hare")).await.unwrap();
            assert_eq!(quoted.objects[0].name, "o'hare");
            assert_eq!(quoted.objects[0].columns[0].name, "x");
            assert!(drv.get_schema("qdb", Some("missing")).await.is_err());

            // execute_read with limit truncation & typed values (TIMESTAMP/SYMBOL/LONG/DOUBLE/UUID/BOOL)
            let qr = drv
                .execute_read(
                    "qdb",
                    "SELECT ts, sym, qty, price, uid, ok FROM trades",
                    Some(2),
                )
                .await
                .unwrap();
            assert!(qr.truncated);
            assert_eq!(qr.rows.len(), 2);
            assert_eq!(
                qr.rows[0],
                vec![
                    Value::Text("2026-12-17T00:00:00.000000Z".into()),
                    Value::Text("BTC-USD".into()),
                    Value::Int(10),
                    Value::Float(99.5),
                    Value::Text("550e8400-e29b-41d4-a716-446655440000".into()),
                    Value::Bool(true),
                ]
            );
            assert_eq!(qr.rows[1][4], Value::Null);
            assert_eq!(qr.rows[1][5], Value::Bool(false));

            // SHOW TABLES (prepare fails -> seamless simple_query fallback)
            let show = drv.execute_read("qdb", "SHOW TABLES", None).await.unwrap();
            assert!(!show.truncated);
            assert_eq!(show.rows, vec![vec![Value::Text("trades".into())]]);

            // Unknown OID (prepare hits pg_catalog.pg_range error -> seamless text fallback)
            let custom = drv
                .execute_read("qdb", "SELECT val FROM unknown_oid_table", None)
                .await
                .unwrap();
            assert_eq!(
                custom.rows,
                vec![vec![Value::Text("0xdeadbeef1234".into())]]
            );

            // stream_read without BEGIN READ ONLY or DECLARE CURSOR
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let sent = drv
                .stream_read(
                    "qdb",
                    ReadSource::Object {
                        object: "trades".into(),
                        filter: None,
                        sort: Vec::new(),
                    },
                    2,
                    tx,
                )
                .await
                .unwrap();
            assert_eq!(sent, 3);
            let mut batches = Vec::new();
            while let Some(b) = rx.recv().await {
                batches.push(b);
            }
            assert!(matches!(&batches[0], ReadBatch::Columns(c) if c.len() == 6));
            assert!(matches!(&batches[1], ReadBatch::Rows(r) if r.len() == 2));
            assert!(matches!(&batches[2], ReadBatch::Rows(r) if r.len() == 1));

            // stream_read with early receiver drop
            let (tx_drop, mut rx_drop) = tokio::sync::mpsc::channel(1);
            let stream_fut = drv.stream_read(
                "qdb",
                ReadSource::Query("SELECT ts, sym, qty, price, uid, ok FROM trades".into()),
                1,
                tx_drop,
            );
            let recv_fut = async move {
                let first = rx_drop.recv().await;
                assert!(matches!(first, Some(ReadBatch::Columns(_))));
                drop(rx_drop);
            };
            let (stream_res, ()) = tokio::join!(stream_fut, recv_fut);
            assert!(stream_res.is_ok());

            assert!(matches!(
                drv.fetch_page(
                    "qdb",
                    PageRequest {
                        object: "trades".into(),
                        limit: 2,
                        offset: 1,
                        sort: Vec::new(),
                        filter: Some("1=1); DROP TABLE trades; --".into()),
                        include_row_id: false,
                        ..Default::default()
                    },
                )
                .await,
                Err(MantaError::QueryRejected(_))
            ));

            // fetch_page uses QuestDB LIMIT lo, hi and parses total_count
            let page = drv
                .fetch_page(
                    "qdb",
                    PageRequest {
                        object: "trades".into(),
                        limit: 2,
                        offset: 1,
                        sort: Vec::new(),
                        filter: None,
                        include_row_id: false,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(page.total_count, Some(3));
            assert_eq!(page.rows.len(), 3);

            // execute_write without transaction probe
            let wr = drv
                .execute_write("qdb", "INSERT INTO \"trades\" (\"sym\") VALUES ('BTC')")
                .await
                .unwrap();
            assert_eq!(wr.rows_affected, 1);

            // import_rows (StopKeep & Skip) via text literals without SAVEPOINT/BEGIN/ROLLBACK
            let (imp_tx, imp_rx) = tokio::sync::mpsc::channel(4);
            let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                let _ = imp_tx
                    .send(ImportBatchMsg::Batch(vec![
                        ImportedRow {
                            row_number: 1,
                            values: vec![Value::Text("ok".into())],
                        },
                        ImportedRow {
                            row_number: 2,
                            values: vec![Value::Text("bad".into())],
                        },
                    ]))
                    .await;
                let _ = imp_tx.send(ImportBatchMsg::Finish).await;
            });
            let imp_out = drv
                .import_rows(
                    "qdb",
                    RowImportPlan {
                        create_table_sql: None,
                        target_table: "trades".into(),
                        columns: vec!["sym".into()],
                        single_transaction: false,
                        on_error: RowErrorPolicy::Skip,
                    },
                    imp_rx,
                    prog_tx,
                )
                .await
                .unwrap();
            while prog_rx.recv().await.is_some() {}
            assert_eq!(imp_out.inserted, 1);
            assert_eq!(imp_out.failed_count, 1);
            assert!(!imp_out.rolled_back);

            // import_rows (StopKeep) stops at first failing row after committing prior row
            let (imp_tx, imp_rx) = tokio::sync::mpsc::channel(4);
            let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                let _ = imp_tx
                    .send(ImportBatchMsg::Batch(vec![
                        ImportedRow {
                            row_number: 1,
                            values: vec![Value::Text("ok".into())],
                        },
                        ImportedRow {
                            row_number: 2,
                            values: vec![Value::Text("bad".into())],
                        },
                    ]))
                    .await;
                let _ = imp_tx.send(ImportBatchMsg::Finish).await;
            });
            let stop_out = drv
                .import_rows(
                    "qdb",
                    RowImportPlan {
                        create_table_sql: None,
                        target_table: "trades".into(),
                        columns: vec!["sym".into()],
                        single_transaction: false,
                        on_error: RowErrorPolicy::StopKeep,
                    },
                    imp_rx,
                    prog_tx,
                )
                .await
                .unwrap();
            while prog_rx.recv().await.is_some() {}
            assert_eq!(stop_out.inserted, 1);
            assert_eq!(stop_out.failed_count, 1);
            assert!(!stop_out.rolled_back);
            assert_eq!(stop_out.fatal_error.as_ref().map(|f| f.row_number), Some(2));

            // execute_script & import_sql (non-transactional)
            let scr = drv
                .execute_script(
                    "qdb",
                    &[
                        "INSERT INTO \"trades\" (\"sym\") VALUES ('ETH')".into(),
                        "SHOW TABLES".into(),
                    ],
                    false,
                    Some(5),
                )
                .await
                .unwrap();
            assert_eq!(scr.statements_executed, 2);
            assert_eq!(scr.total_rows_affected, 1);

            let (sql_tx, sql_rx) = tokio::sync::mpsc::channel(4);
            let (sql_prog_tx, mut sql_prog_rx) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                let _ = sql_tx
                    .send(SqlStreamMsg::Statement(SqlChunk {
                        index: 1,
                        line: 1,
                        sql: "INSERT INTO \"trades\" (\"sym\") VALUES ('ADA')".into(),
                    }))
                    .await;
                let _ = sql_tx
                    .send(SqlStreamMsg::Statement(SqlChunk {
                        index: 2,
                        line: 2,
                        sql: "FAIL_STMT".into(),
                    }))
                    .await;
                let _ = sql_tx.send(SqlStreamMsg::Finish).await;
            });
            let sql_out = drv
                .import_sql("qdb", false, true, sql_rx, sql_prog_tx)
                .await
                .unwrap();
            while sql_prog_rx.recv().await.is_some() {}
            assert_eq!(sql_out.executed, 1);
            assert_eq!(sql_out.failed_count, 1);
            assert!(!sql_out.rolled_back);
            assert_eq!(drv.cancels_fired(), 0);

            drv.close().await.unwrap();
            handle.abort();

            // Verify zero Postgres-only / transactional SQL crossed the wire on simple-query path.
            let seen = queries.lock().unwrap().clone();
            let simple_queries: Vec<&String> =
                seen.iter().filter(|q| !q.starts_with("PREPARE:")).collect();
            for forbidden in [
                "BEGIN",
                "COMMIT",
                "ROLLBACK",
                "SAVEPOINT",
                "DECLARE",
                "FETCH",
                "OFFSET",
                "pg_backend_pid",
                "pg_advisory_unlock_all",
                "pg_class",
                "pg_attribute",
                "pg_enum",
                "pg_sequences",
                "pg_proc",
                "pg_database",
                "DISCARD",
                "UNLISTEN",
            ] {
                assert!(
                    !simple_queries
                        .iter()
                        .any(|q| q.to_ascii_uppercase().contains(&forbidden.to_ascii_uppercase())),
                    "QuestDB emitted forbidden SQL `{forbidden}`: {simple_queries:?}"
                );
            }
        }

        #[tokio::test]
        async fn questdb_errored_read_and_stream_discard_connection_from_pool() {
            let (port, startups, _queries, handle) = spawn_mock_questdb().await;
            let mut cfg = ConnectionConfig::new(
                "qd-err-pool",
                EngineKind::QuestDb,
                manta_core::connection::EnvTag::Local,
            );
            cfg.host = Some("127.0.0.1".into());
            cfg.port = Some(port);
            let ssh = Arc::new(SshTunnelManager::new(
                Vec::new(),
                std::env::temp_dir().join("manta-qd-err-pool-kh"),
            ));
            let drv = PostgresDriver::connect(&cfg, &ResolvedSecrets::default(), ssh)
                .await
                .unwrap();

            assert_eq!(startups.lock().unwrap().len(), 1);

            // Successful read reuses the initial pooled connection.
            drv.execute_read("qdb", "SELECT 1", None).await.unwrap();
            assert_eq!(startups.lock().unwrap().len(), 1);

            // Errored read must discard the connection instead of returning it to the pool.
            assert!(drv.execute_read("qdb", "SELECT * FROM FAIL_STMT", None).await.is_err());
            drv.execute_read("qdb", "SELECT 1", None).await.unwrap();
            assert_eq!(
                startups.lock().unwrap().len(),
                2,
                "errored QuestDB execute_read connection must be discarded, not reused"
            );

            // Errored stream_read must also discard the connection instead of returning it to the pool.
            let (tx, _rx) = tokio::sync::mpsc::channel(4);
            assert!(
                drv.stream_read(
                    "qdb",
                    ReadSource::Query("SELECT * FROM FAIL_STMT".into()),
                    4,
                    tx,
                )
                .await
                .is_err()
            );
            let (tx2, mut rx2) = tokio::sync::mpsc::channel(4);
            drv.stream_read("qdb", ReadSource::Query("SELECT 1".into()), 4, tx2)
                .await
                .unwrap();
            while rx2.recv().await.is_some() {}
            assert_eq!(
                startups.lock().unwrap().len(),
                3,
                "errored QuestDB stream_read connection must be discarded, not reused"
            );

            drv.close().await.unwrap();
            handle.abort();
        }
    }
}
