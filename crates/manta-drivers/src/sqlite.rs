//! SQLite driver (rusqlite on `spawn_blocking`, one connection per driver).

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets, SshConfig};
use manta_core::driver::{
    CellEdit, ColumnInfo, ColumnOrigin, DataModel, DriverAdapter, DriverCapabilities, FailedRow,
    FailedStatement, ForeignKeyInfo, ImportBatchMsg, ImportedRow, IndexInfo, ObjectSchema,
    PageRequest, QueryResult, ReadBatch, ReadSource, ReferencingKey, RoutineDefinition,
    RoutineInfo, RoutineKind, RowErrorPolicy, RowImportOutcome, RowImportPlan, RowImportProgress,
    RowMutation, SQLITE_ROWID_COL, SchemaSummary, ScriptRunResult, ScriptStatementOutcome,
    SqlChunk, SqlImportOutcome, SqlImportProgress, SqlStreamMsg, Value, script_sql_preview,
};
use manta_core::{MantaError, Result};
use regex::RegexBuilder;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, params_from_iter};

use crate::sql_util::{
    batch_row_cap, build_batch_insert_sql_in, build_delete_sql_in, build_edit_sql_in,
    build_insert_sql_in, build_page_sql_in, build_select_sql_in, delete_bind_values,
    edit_bind_values, quote_ident, strip_hidden_row_id,
};

const ENGINE: EngineKind = EngineKind::Sqlite;

fn db_err(e: rusqlite::Error) -> MantaError {
    MantaError::Driver(e.to_string())
}

/// Schema qualifier for SQL: `None` for the default `main` schema.
fn schema_of(database: &str) -> Option<&str> {
    (database != "main").then_some(database)
}

fn to_sql(v: &Value) -> SqlValue {
    match v {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(i64::from(*b)),
        Value::Int(i) => SqlValue::Integer(*i),
        Value::Float(f) => SqlValue::Real(*f),
        Value::Text(s) => SqlValue::Text(s.clone()),
        Value::Bytes(b) => SqlValue::Blob(b.clone()),
        Value::Json(j) => SqlValue::Text(j.to_string()),
    }
}

fn from_sql(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Int(i),
        ValueRef::Real(f) => Value::Float(f),
        ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::Bytes(b.to_vec()),
    }
}

/// Result-column metadata of a prepared statement.
fn column_infos(stmt: &rusqlite::Statement<'_>) -> Vec<ColumnInfo> {
    let metas = stmt.columns_with_metadata();
    stmt.columns()
        .into_iter()
        .zip(metas)
        .map(|(c, m)| {
            let origin = match (m.table_name(), m.origin_name()) {
                (Some(table), Some(column)) if !table.is_empty() && !column.is_empty() => {
                    Some(ColumnOrigin {
                        database: m.database_name().map(str::to_string),
                        table: table.to_string(),
                        column: column.to_string(),
                    })
                }
                _ => None,
            };
            ColumnInfo {
                name: c.name().to_string(),
                data_type: c.decl_type().unwrap_or_default().to_string(),
                nullable: true,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }
        })
        .collect()
}

/// Runs `sql` and collects up to `limit` rows (plus a truncation flag).
fn run_query(conn: &Connection, sql: &str, limit: Option<usize>) -> Result<QueryResult> {
    let start = Instant::now();
    let mut stmt = conn.prepare(sql).map_err(db_err)?;
    let columns = column_infos(&stmt);
    let width = columns.len();
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut cursor = stmt.query([]).map_err(db_err)?;
    while let Some(row) = cursor.next().map_err(db_err)? {
        if limit.is_some_and(|l| rows.len() >= l) {
            truncated = true;
            break;
        }
        let mut out = Vec::with_capacity(width);
        for i in 0..width {
            out.push(from_sql(row.get_ref(i).map_err(db_err)?));
        }
        rows.push(out);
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

/// Runs `f` on the read path: `PRAGMA query_only = ON`, plus an authorizer that denies
/// ATTACH/DETACH, PRAGMAs outside a read-only allowlist and transaction control, and no attachable databases.
/// All of it is undone afterwards, even when `f` fails.
fn read_only<T>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    use rusqlite::hooks::{AuthAction, Authorization};
    use rusqlite::limits::Limit;

    conn.pragma_update(None, "query_only", true)
        .map_err(db_err)?;
    conn.authorizer(Some(|ctx: rusqlite::hooks::AuthContext<'_>| {
        match ctx.action {
            AuthAction::Attach { .. }
            | AuthAction::Detach { .. }
            | AuthAction::Transaction { .. }
            | AuthAction::Savepoint { .. } => Authorization::Deny,
            AuthAction::Pragma {
                pragma_name,
                pragma_value,
            } => {
                let name = pragma_name.to_ascii_lowercase();
                let introspection = matches!(
                    name.as_str(),
                    "table_info"
                        | "table_xinfo"
                        | "table_list"
                        | "index_list"
                        | "index_info"
                        | "index_xinfo"
                        | "foreign_key_list"
                        | "database_list"
                );
                // These are read-only only when queried, not set.
                let query_only = pragma_value.is_none()
                    && matches!(
                        name.as_str(),
                        "journal_mode" | "foreign_keys" | "integrity_check"
                    );
                if introspection || query_only {
                    Authorization::Allow
                } else {
                    Authorization::Deny
                }
            }
            _ => Authorization::Allow,
        }
    }));
    let old_attached = conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0);
    let out = f(conn);
    if let Ok(old) = old_attached {
        let _ = conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, old);
    }
    conn.authorizer(None::<fn(rusqlite::hooks::AuthContext<'_>) -> Authorization>);
    let reset = conn
        .pragma_update(None, "query_only", false)
        .map_err(db_err);
    let value = out?;
    reset?;
    Ok(value)
}

struct RemoteSqliteSync {
    ssh: Arc<crate::ssh::SshTunnelManager>,
    ssh_cfg: SshConfig,
    secrets: ResolvedSecrets,
    remote_path: String,
    local_temp_path: std::path::PathBuf,
    sync_lock: tokio::sync::Mutex<()>,
}

impl Drop for RemoteSqliteSync {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.local_temp_path);
        let p = self.local_temp_path.to_string_lossy();
        let _ = std::fs::remove_file(format!("{p}-wal"));
        let _ = std::fs::remove_file(format!("{p}-shm"));
    }
}

pub struct SqliteDriver {
    conn: Arc<Mutex<Option<Connection>>>,
    remote_sync: Option<Arc<RemoteSqliteSync>>,
}

/// Sets the flag when dropped while armed: the execution's future was cancelled.
struct CancelOnDrop {
    flag: Arc<AtomicBool>,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, Ordering::SeqCst);
        }
    }
}

/// VM instructions between progress-handler checks of the cancel flag.
const PROGRESS_STEPS: i32 = 1000;

fn value_ref_to_text(v: ValueRef<'_>) -> Option<Cow<'_, str>> {
    match v {
        ValueRef::Null | ValueRef::Blob(_) => None,
        ValueRef::Text(bytes) => Some(String::from_utf8_lossy(bytes)),
        ValueRef::Integer(i) => Some(Cow::Owned(i.to_string())),
        ValueRef::Real(f) => Some(Cow::Owned(f.to_string())),
    }
}

/// Registers SQLite's `REGEXP` operator (`regexp(pattern, value)`) as case-insensitive regex.
fn register_regexp(conn: &Connection) -> std::result::Result<(), rusqlite::Error> {
    conn.create_scalar_function(
        "regexp",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let pattern_raw = ctx.get_raw(0);
            if matches!(pattern_raw, ValueRef::Blob(_)) {
                return Err(rusqlite::Error::UserFunctionError(
                    "REGEXP pattern must be text".into(),
                ));
            }
            let Some(pattern) = value_ref_to_text(pattern_raw) else {
                return Ok(false);
            };
            let Some(text) = value_ref_to_text(ctx.get_raw(1)) else {
                return Ok(false);
            };
            let re = RegexBuilder::new(&pattern)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
                .map_err(|e| rusqlite::Error::UserFunctionError(Box::new(e)))?;
            Ok(re.is_match(&text))
        },
    )
}

impl SqliteDriver {
    /// Opens the database at `cfg.file_path` (`:memory:` allowed).
    pub async fn connect(cfg: &ConnectionConfig, secrets: &ResolvedSecrets) -> Result<Self> {
        Self::connect_with_ssh(cfg, secrets, None).await
    }

    /// Opens the database at `cfg.file_path`, downloading a local working copy via SSH when
    /// `cfg.ssh` is enabled and `ssh` is provided.
    pub async fn connect_with_ssh(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Option<Arc<crate::ssh::SshTunnelManager>>,
    ) -> Result<Self> {
        let configured_path = cfg
            .file_path
            .clone()
            .ok_or_else(|| MantaError::Connection("sqlite connection has no file path".into()))?;

        let (open_path, remote_sync) = if let (Some(ssh_cfg), Some(ssh_mgr)) =
            (cfg.ssh.as_ref().filter(|s| !s.host.trim().is_empty()), ssh)
        {
            let remote_path = configured_path.to_string_lossy().into_owned();
            if remote_path.trim().is_empty() || remote_path == ":memory:" {
                return Err(MantaError::Connection(
                    "remote SQLite over SSH requires a remote file path".into(),
                ));
            }
            let local_temp_path = std::env::temp_dir().join(format!(
                "manta-remote-sqlite-{}.db",
                uuid::Uuid::new_v4()
            ));
            if let Err(err) = ssh_mgr
                .download_file(ssh_cfg, secrets, &remote_path, &local_temp_path)
                .await
            {
                let _ = std::fs::remove_file(&local_temp_path);
                return Err(err);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &local_temp_path,
                    std::fs::Permissions::from_mode(0o600),
                );
            }
            let sync = Arc::new(RemoteSqliteSync {
                ssh: ssh_mgr,
                ssh_cfg: ssh_cfg.clone(),
                secrets: secrets.clone(),
                remote_path,
                local_temp_path: local_temp_path.clone(),
                sync_lock: tokio::sync::Mutex::new(()),
            });
            (local_temp_path, Some(sync))
        } else {
            (configured_path, None)
        };

        let key = secrets.sqlcipher_key.clone();
        let remote_for_drv = remote_sync.clone();
        tokio::task::spawn_blocking(move || {
            let conn = Connection::open(&open_path)
                .map_err(|e| MantaError::Connection(format!("open {}: {e}", open_path.display())))?;
            conn.busy_timeout(std::time::Duration::from_secs(5))
                .map_err(db_err)?;
            apply_key(&conn, key.as_deref())?;
            // Fail now (not on first query) if the file is not a usable database.
            conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
                .map_err(|e| MantaError::Connection(format!("not a usable database: {e}")))?;
            register_regexp(&conn).map_err(db_err)?;
            Ok(Self {
                conn: Arc::new(Mutex::new(Some(conn))),
                remote_sync: remote_for_drv,
            })
        })
        .await
        .map_err(|e| MantaError::Connection(format!("open task failed: {e}")))?
    }

    async fn sync_remote_if_needed(&self) -> Result<()> {
        let Some(remote) = &self.remote_sync else {
            return Ok(());
        };
        let _guard = remote.sync_lock.lock().await;
        // Flush any WAL pages into the main DB file before uploading.
        let _ = self
            .with_conn(|conn| {
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                Ok(())
            })
            .await;
        remote
            .ssh
            .upload_file(
                &remote.ssh_cfg,
                &remote.secrets,
                &remote.local_temp_path,
                &remote.remote_path,
            )
            .await
    }

    /// Runs `f` on the connection. Dropping the returned future aborts exactly this
    /// execution: a drop guard sets a per-execution flag that a progress handler (installed
    /// for the duration of `f` only) turns into an abort of the running statement.
    async fn with_conn<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slot = self.conn.clone();
        let flag = Arc::new(AtomicBool::new(false));
        let mut guard = CancelOnDrop {
            flag: flag.clone(),
            armed: true,
        };
        let out = tokio::task::spawn_blocking(move || {
            let mut locked = slot.lock().unwrap_or_else(|e| e.into_inner());
            let conn = locked
                .as_mut()
                .ok_or_else(|| MantaError::Connection("connection is closed".into()))?;
            if flag.load(Ordering::SeqCst) {
                return Err(MantaError::Driver("execution cancelled".into()));
            }
            let seen = flag.clone();
            conn.progress_handler(PROGRESS_STEPS, Some(move || seen.load(Ordering::SeqCst)));
            let out = f(conn);
            conn.progress_handler(0, None::<fn() -> bool>);
            out
        })
        .await
        .map_err(|e| MantaError::Driver(format!("blocking task failed: {e}")))?;
        guard.armed = false;
        out
    }
}

#[cfg(feature = "sqlcipher")]
fn apply_key(conn: &Connection, key: Option<&str>) -> Result<()> {
    if let Some(key) = key {
        conn.pragma_update(None, "key", key).map_err(db_err)?;
    }
    Ok(())
}

#[cfg(not(feature = "sqlcipher"))]
fn apply_key(_conn: &Connection, key: Option<&str>) -> Result<()> {
    match key {
        Some(_) => Err(MantaError::Unsupported(
            "encrypted databases need the `sqlcipher` feature".into(),
        )),
        None => Ok(()),
    }
}

fn pragma_rows<T>(
    conn: &Connection,
    sql: &str,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut stmt = conn.prepare(sql).map_err(db_err)?;
    let rows = stmt.query_map([], map).map_err(db_err)?;
    rows.collect::<rusqlite::Result<_>>().map_err(db_err)
}

fn primary_key_columns(conn: &Connection, db_quoted: &str, table: &str) -> Result<Vec<String>> {
    let tbl = quote_ident(ENGINE, table);
    let mut pk_cols = pragma_rows(
        conn,
        &format!("PRAGMA {db_quoted}.table_info({tbl})"),
        |r| Ok((r.get::<_, i64>(5)?, r.get::<_, String>(1)?)),
    )?;
    pk_cols.retain(|(pk, _)| *pk > 0);
    pk_cols.sort_by_key(|(pk, _)| *pk);
    Ok(pk_cols.into_iter().map(|(_, name)| name).collect())
}

fn table_foreign_keys(
    conn: &Connection,
    db_quoted: &str,
    table: &str,
) -> Result<Vec<ForeignKeyInfo>> {
    let tbl = quote_ident(ENGINE, table);
    // One row per (fk id, column); rows for a key are contiguous and ordered by seq.
    let fk_rows = pragma_rows(
        conn,
        &format!("PRAGMA {db_quoted}.foreign_key_list({tbl})"),
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        },
    )?;
    let mut foreign_keys: Vec<ForeignKeyInfo> = Vec::new();
    let mut last_id = None;
    for (id, ref_table, from, to, on_update, on_delete) in fk_rows {
        if last_id != Some(id) {
            foreign_keys.push(ForeignKeyInfo {
                name: None,
                columns: Vec::new(),
                referenced_table: ref_table,
                referenced_columns: Vec::new(),
                referenced_database: None,
                on_delete: (!on_delete.is_empty()).then_some(on_delete),
                on_update: (!on_update.is_empty()).then_some(on_update),
            });
            last_id = Some(id);
        }
        let fk = foreign_keys.last_mut().expect("pushed above");
        fk.columns.push(from);
        fk.referenced_columns.extend(to);
    }
    for fk in &mut foreign_keys {
        if fk.referenced_columns.is_empty() {
            fk.referenced_columns = primary_key_columns(conn, db_quoted, &fk.referenced_table)?;
        }
    }
    Ok(foreign_keys)
}

fn object_schema(
    conn: &Connection,
    database: &str,
    name: &str,
    kind: String,
) -> Result<ObjectSchema> {
    let db = quote_ident(ENGINE, database);
    let tbl = quote_ident(ENGINE, name);

    let columns = pragma_rows(conn, &format!("PRAGMA {db}.table_info({tbl})"), |r| {
        Ok(ColumnInfo {
            name: r.get(1)?,
            data_type: r.get(2)?,
            nullable: r.get::<_, i64>(3)? == 0,
            is_primary_key: r.get::<_, i64>(5)? > 0,
            default_value: r.get(4)?,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        })
    })?;

    let index_list = pragma_rows(conn, &format!("PRAGMA {db}.index_list({tbl})"), |r| {
        Ok((
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? != 0,
            r.get::<_, String>(3)? == "pk",
        ))
    })?;
    let mut indexes = Vec::new();
    for (idx_name, is_unique, is_primary) in index_list {
        let cols = pragma_rows(
            conn,
            &format!("PRAGMA {db}.index_info({})", quote_ident(ENGINE, &idx_name)),
            |r| r.get::<_, Option<String>>(2),
        )?;
        indexes.push(IndexInfo {
            name: idx_name,
            columns: cols.into_iter().map(Option::unwrap_or_default).collect(),
            is_unique,
            is_primary,
            constraint_name: None,
            is_immutable: false,
            ..Default::default()
        });
    }

    let foreign_keys = table_foreign_keys(conn, &db, name)?;

    Ok(ObjectSchema {
        name: name.to_string(),
        schema: Some(database.to_string()),
        kind,
        columns,
        indexes,
        foreign_keys,
    })
}

#[async_trait]
impl DriverAdapter for SqliteDriver {
    fn engine(&self) -> EngineKind {
        ENGINE
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::Tabular,
            supports_schemas: false,
            supports_transactions: true,
            supports_explain: true,
            supports_cancel: true,
            supports_inline_edit: true,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        self.with_conn(|conn| pragma_rows(conn, "PRAGMA database_list", |r| r.get(1)))
            .await
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let database = database.to_string();
        let object = object.map(str::to_string);
        self.with_conn(move |conn| {
            let master = format!("{}.sqlite_master", quote_ident(ENGINE, &database));
            let mut sql = format!(
                "SELECT name, type FROM {master} WHERE type IN ('table','view') \
                 AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'"
            );
            if object.is_some() {
                sql.push_str(" AND name = ?1 COLLATE NOCASE");
            }
            sql.push_str(" ORDER BY name");
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let map = |r: &rusqlite::Row<'_>| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?));
            let found: Vec<(String, String)> = match &object {
                Some(o) => stmt.query_map([o], map),
                None => stmt.query_map([], map),
            }
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)?;
            if let Some(o) = &object
                && found.is_empty()
            {
                return Err(MantaError::Driver(format!("object not found: {o}")));
            }
            let objects = found
                .into_iter()
                .map(|(name, kind)| object_schema(conn, &database, &name, kind))
                .collect::<Result<_>>()?;
            Ok(SchemaSummary { database, objects })
        })
        .await
    }

    async fn list_routines(&self, database: &str) -> Result<Vec<RoutineInfo>> {
        let database = database.to_string();
        self.with_conn(move |conn| {
            let master = format!("{}.sqlite_master", quote_ident(ENGINE, &database));
            let sql =
                format!("SELECT name, tbl_name FROM {master} WHERE type = 'trigger' ORDER BY name");
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            Ok(rows
                .into_iter()
                .map(|(name, table)| RoutineInfo {
                    kind: RoutineKind::Trigger,
                    schema: Some(database.clone()),
                    name,
                    signature: None,
                    table: Some(table),
                })
                .collect())
        })
        .await
    }

    async fn routine_definition(
        &self,
        database: &str,
        routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        let database = database.to_string();
        let name = routine.name.clone();
        self.with_conn(move |conn| {
            let master = format!("{}.sqlite_master", quote_ident(ENGINE, &database));
            let sql =
                format!("SELECT tbl_name, sql FROM {master} WHERE type = 'trigger' AND name = ?1");
            let row = conn
                .query_row(&sql, [&name], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(db_err(e)),
                })?;
            Ok(row.map(|(table, ddl)| RoutineDefinition {
                ddl,
                properties: vec![("table".to_string(), table)],
            }))
        })
        .await
    }

    async fn view_definition(
        &self,
        database: &str,
        _schema: Option<&str>,
        name: &str,
    ) -> Result<Option<String>> {
        let database = database.to_string();
        let name = name.to_string();
        self.with_conn(move |conn| {
            let master = format!("{}.sqlite_master", quote_ident(ENGINE, &database));
            let sql = format!("SELECT sql FROM {master} WHERE type = 'view' AND name = ?1");
            conn.query_row(&sql, [&name], |r| r.get::<_, Option<String>>(0))
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(db_err(e)),
                })
        })
        .await
    }

    async fn referencing_keys(&self, database: &str, object: &str) -> Result<Vec<ReferencingKey>> {
        let database = database.to_string();
        let object = object.to_string();
        self.with_conn(move |conn| {
            let db = quote_ident(ENGINE, &database);
            let master = format!("{db}.sqlite_master");
            let sql = format!(
                "SELECT name FROM {master} WHERE type = 'table' \
                 AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name"
            );
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let tables: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(db_err)?
                .collect::<rusqlite::Result<_>>()
                .map_err(db_err)?;
            let mut out = Vec::new();
            for table in tables {
                for fk in table_foreign_keys(conn, &db, &table)? {
                    if fk.referenced_table.eq_ignore_ascii_case(&object) {
                        out.push(ReferencingKey {
                            name: fk.name,
                            table: table.clone(),
                            database: None,
                            columns: fk.columns,
                            referenced_columns: fk.referenced_columns,
                        });
                    }
                }
            }
            Ok(out)
        })
        .await
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let database = database.to_string();
        self.with_conn(move |conn| {
            let (sql, count_sql) = build_page_sql_in(ENGINE, schema_of(&database), &req);
            read_only(conn, |conn| {
                let mut page = match run_query(conn, &sql, None) {
                    Ok(mut p) => {
                        if req.include_row_id {
                            strip_hidden_row_id(&mut p, SQLITE_ROWID_COL);
                        }
                        p
                    }
                    Err(_) if req.include_row_id => {
                        let fallback = PageRequest {
                            include_row_id: false,
                            ..req.clone()
                        };
                        let (fallback_sql, _) =
                            build_page_sql_in(ENGINE, schema_of(&database), &fallback);
                        run_query(conn, &fallback_sql, None)?
                    }
                    Err(e) => return Err(e),
                };
                let total: i64 = conn
                    .query_row(&count_sql, [], |r| r.get(0))
                    .map_err(db_err)?;
                page.total_count = Some(total as u64);
                Ok(page)
            })
        })
        .await
    }

    async fn execute_read(
        &self,
        _database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let query = query.to_string();
        self.with_conn(move |conn| read_only(conn, |conn| run_query(conn, &query, limit)))
            .await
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
            } => build_select_sql_in(
                ENGINE,
                schema_of(database),
                &object,
                filter.as_deref(),
                &sort,
            ),
        };
        // `with_conn` runs on a blocking thread, so `blocking_send` is allowed here.
        self.with_conn(move |conn| {
            read_only(conn, |conn| {
                let mut stmt = conn.prepare(&sql).map_err(db_err)?;
                let columns = column_infos(&stmt);
                let width = columns.len();
                if tx.blocking_send(ReadBatch::Columns(columns)).is_err() {
                    return Ok(0);
                }
                let mut sent = 0u64;
                let mut rows = Vec::with_capacity(batch);
                let mut cursor = stmt.query([]).map_err(db_err)?;
                while let Some(row) = cursor.next().map_err(db_err)? {
                    let mut out = Vec::with_capacity(width);
                    for i in 0..width {
                        out.push(from_sql(row.get_ref(i).map_err(db_err)?));
                    }
                    rows.push(out);
                    if rows.len() == batch {
                        let n = rows.len() as u64;
                        let full = std::mem::replace(&mut rows, Vec::with_capacity(batch));
                        if tx.blocking_send(ReadBatch::Rows(full)).is_err() {
                            return Ok(sent);
                        }
                        sent += n;
                    }
                }
                if !rows.is_empty() {
                    let n = rows.len() as u64;
                    if tx.blocking_send(ReadBatch::Rows(rows)).is_err() {
                        return Ok(sent);
                    }
                    sent += n;
                }
                Ok(sent)
            })
        })
        .await
    }

    async fn execute_write(&self, _database: &str, statement: &str) -> Result<QueryResult> {
        let statement = statement.to_string();
        let res = self
            .with_conn(move |conn| {
                let start = Instant::now();
                // `changes()` only covers the last statement; the delta covers the whole batch.
                let before = conn.total_changes();
                if let Err(e) = conn.execute_batch(&statement) {
                    if !conn.is_autocommit() {
                        let _ = conn.execute_batch("ROLLBACK");
                    }
                    return Err(db_err(e));
                }
                if !conn.is_autocommit() {
                    let _ = conn.execute_batch("ROLLBACK");
                    return Err(MantaError::QueryRejected(
                        "statement left a transaction open".into(),
                    ));
                }
                Ok(QueryResult {
                    rows_affected: conn.total_changes() - before,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            })
            .await?;
        self.sync_remote_if_needed().await?;
        Ok(res)
    }

    async fn execute_script(
        &self,
        _database: &str,
        statements: &[String],
        wrap_tx: bool,
        row_limit: Option<usize>,
    ) -> Result<ScriptRunResult> {
        let statements = statements.to_vec();
        let res = self.with_conn(move |conn| {
            let start = Instant::now();
            if statements.is_empty() {
                return Ok(ScriptRunResult::default());
            }
            if wrap_tx {
                conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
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
                let before = conn.total_changes();
                let mut stmt = match conn.prepare(sql) {
                    Ok(s) => s,
                    Err(e) => {
                        rollback_if_in_tx(conn);
                        return Err(if is_interrupted(&e) {
                            MantaError::Cancelled
                        } else {
                            MantaError::Driver(format!("Statement #{stmt_num} failed: {e}"))
                        });
                    }
                };
                if stmt.column_count() > 0 {
                    let columns = column_infos(&stmt);
                    let width = columns.len();
                    let mut rows = Vec::new();
                    let mut truncated = false;
                    let query_res: std::result::Result<(), rusqlite::Error> = (|| {
                        let mut cursor = stmt.query([])?;
                        while let Some(row) = cursor.next()? {
                            if row_limit.is_some_and(|l| rows.len() >= l) {
                                truncated = true;
                                break;
                            }
                            let mut out = Vec::with_capacity(width);
                            for i in 0..width {
                                out.push(from_sql(row.get_ref(i)?));
                            }
                            rows.push(out);
                        }
                        Ok(())
                    })(
                    );
                    drop(stmt);
                    if let Err(e) = query_res {
                        rollback_if_in_tx(conn);
                        return Err(if is_interrupted(&e) {
                            MantaError::Cancelled
                        } else {
                            MantaError::Driver(format!("Statement #{stmt_num} failed: {e}"))
                        });
                    }
                    let delta = conn.total_changes().saturating_sub(before);
                    total_rows_affected += delta;
                    let elapsed_ms = stmt_start.elapsed().as_millis() as u64;
                    let qr = QueryResult {
                        columns,
                        rows,
                        rows_affected: delta,
                        execution_time_ms: elapsed_ms,
                        truncated,
                        total_count: None,
                        row_ids: Vec::new(),
                    };
                    outcomes.push(ScriptStatementOutcome {
                        index: stmt_num,
                        sql_preview: script_sql_preview(sql),
                        rows_affected: delta,
                        execution_time_ms: elapsed_ms,
                        result: Some(qr.clone()),
                    });
                    last_result = Some(qr);
                } else {
                    let exec_res = stmt.execute([]);
                    drop(stmt);
                    if let Err(e) = exec_res {
                        rollback_if_in_tx(conn);
                        return Err(if is_interrupted(&e) {
                            MantaError::Cancelled
                        } else {
                            MantaError::Driver(format!("Statement #{stmt_num} failed: {e}"))
                        });
                    }
                    let delta = conn.total_changes().saturating_sub(before);
                    total_rows_affected += delta;
                    outcomes.push(ScriptStatementOutcome {
                        index: stmt_num,
                        sql_preview: script_sql_preview(sql),
                        rows_affected: delta,
                        execution_time_ms: stmt_start.elapsed().as_millis() as u64,
                        result: None,
                    });
                }
                executed += 1;
            }

            if wrap_tx {
                conn.execute_batch("COMMIT").map_err(|e| {
                    rollback_if_in_tx(conn);
                    db_err(e)
                })?;
            } else if !conn.is_autocommit() {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(MantaError::QueryRejected(
                    "script left a transaction open".into(),
                ));
            }

            Ok(ScriptRunResult {
                statements_executed: executed,
                total_rows_affected,
                execution_time_ms: start.elapsed().as_millis() as u64,
                last_result,
                outcomes,
            })
        })
        .await?;
        if res.total_rows_affected > 0 || self.remote_sync.is_some() {
            self.sync_remote_if_needed().await?;
        }
        Ok(res)
    }

    async fn apply_edits(&self, database: &str, table: &str, edits: &[CellEdit]) -> Result<u64> {
        let mutations: Vec<RowMutation> = edits.iter().cloned().map(RowMutation::Update).collect();
        self.apply_mutations(database, table, &mutations).await
    }

    async fn apply_mutations(
        &self,
        database: &str,
        table: &str,
        mutations: &[RowMutation],
    ) -> Result<u64> {
        let database = database.to_string();
        let table = table.to_string();
        let mutations = mutations.to_vec();
        let affected = self
            .with_conn(move |conn| {
                // Dropping `tx` on error rolls everything back.
                let tx = conn.transaction().map_err(db_err)?;
            let mut affected = 0u64;
            for mutation in &mutations {
                match mutation {
                    RowMutation::Update(edit) => {
                        let sql = build_edit_sql_in(ENGINE, schema_of(&database), &table, edit)?;
                        let params = edit_bind_values(edit).into_iter().map(to_sql);
                        affected +=
                            tx.execute(&sql, params_from_iter(params)).map_err(db_err)? as u64;
                    }
                    RowMutation::Insert(insert) => {
                        let sql = build_insert_sql_in(ENGINE, schema_of(&database), &table, insert);
                        let params = insert.values.iter().map(|(_, v)| to_sql(v));
                        affected +=
                            tx.execute(&sql, params_from_iter(params)).map_err(db_err)? as u64;
                    }
                    RowMutation::Delete(delete) => {
                        let sql =
                            build_delete_sql_in(ENGINE, schema_of(&database), &table, delete)?;
                        let params = delete_bind_values(delete).into_iter().map(to_sql);
                        affected +=
                            tx.execute(&sql, params_from_iter(params)).map_err(db_err)? as u64;
                    }
                }
            }
            tx.commit().map_err(db_err)?;
            Ok(affected)
        })
        .await?;
        self.sync_remote_if_needed().await?;
        Ok(affected)
    }

    async fn import_rows(
        &self,
        database: &str,
        plan: RowImportPlan,
        mut rx: tokio::sync::mpsc::Receiver<ImportBatchMsg>,
        progress_tx: tokio::sync::mpsc::Sender<RowImportProgress>,
    ) -> Result<RowImportOutcome> {
        if plan.columns.is_empty() {
            return Err(MantaError::QueryRejected(
                "import requires at least one column".into(),
            ));
        }
        let database = database.to_string();
        let out = self
            .with_conn(move |conn| {
                sqlite_import_rows(conn, &database, &plan, &mut rx, &progress_tx)
            })
            .await?;
        self.sync_remote_if_needed().await?;
        Ok(out)
    }

    async fn import_sql(
        &self,
        database: &str,
        single_transaction: bool,
        continue_on_error: bool,
        mut rx: tokio::sync::mpsc::Receiver<SqlStreamMsg>,
        progress_tx: tokio::sync::mpsc::Sender<SqlImportProgress>,
    ) -> Result<SqlImportOutcome> {
        let _ = database;
        let out = self
            .with_conn(move |conn| {
                sqlite_import_sql(
                    conn,
                    single_transaction,
                    continue_on_error,
                    &mut rx,
                    &progress_tx,
                )
            })
            .await?;
        self.sync_remote_if_needed().await?;
        Ok(out)
    }

    async fn close(&self) -> Result<()> {
        let slot = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let conn = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            match conn {
                Some(c) => c.close().map_err(|(_, e)| db_err(e)),
                None => Ok(()),
            }
        })
        .await
        .map_err(|e| MantaError::Driver(format!("close task failed: {e}")))?
    }
}

fn sql_snippet(sql: &str) -> String {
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

fn is_interrupted(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::OperationInterrupted
    )
}

fn rollback_if_in_tx(conn: &Connection) {
    if !conn.is_autocommit() {
        let _ = conn.execute_batch("ROLLBACK");
    }
}

fn exec_sqlite_batch(
    conn: &Connection,
    schema: Option<&str>,
    table: &str,
    columns: &[String],
    rows: &[ImportedRow],
) -> std::result::Result<(), rusqlite::Error> {
    let sql = build_batch_insert_sql_in(ENGINE, schema, table, columns, rows.len())
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let mut stmt = conn.prepare_cached(&sql)?;
    let params: Vec<SqlValue> = rows
        .iter()
        .flat_map(|r| r.values.iter().map(to_sql))
        .collect();
    stmt.execute(params_from_iter(params))?;
    Ok(())
}

fn exec_sqlite_one(
    conn: &Connection,
    single_sql: &str,
    row: &ImportedRow,
) -> std::result::Result<(), rusqlite::Error> {
    let mut stmt = conn.prepare_cached(single_sql)?;
    let params = row.values.iter().map(to_sql);
    stmt.execute(params_from_iter(params))?;
    Ok(())
}

fn sqlite_import_rows(
    conn: &Connection,
    database: &str,
    plan: &RowImportPlan,
    rx: &mut tokio::sync::mpsc::Receiver<ImportBatchMsg>,
    progress_tx: &tokio::sync::mpsc::Sender<RowImportProgress>,
) -> Result<RowImportOutcome> {
    let schema = schema_of(database);
    let cap = batch_row_cap(ENGINE, plan.columns.len(), 500);
    let single_sql =
        build_batch_insert_sql_in(ENGINE, schema, &plan.target_table, &plan.columns, 1)?;

    if plan.single_transaction {
        conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
    }

    if let Some(ddl) = &plan.create_table_sql
        && let Err(e) = conn.execute_batch(ddl)
    {
        rollback_if_in_tx(conn);
        return Err(db_err(e));
    }

    let mut total_inserted = 0u64;
    let mut total_failed = 0u64;

    loop {
        match rx.blocking_recv() {
            None => {
                rollback_if_in_tx(conn);
                return Err(MantaError::Cancelled);
            }
            Some(ImportBatchMsg::Finish) => {
                if plan.single_transaction {
                    conn.execute_batch("COMMIT").map_err(|e| {
                        rollback_if_in_tx(conn);
                        db_err(e)
                    })?;
                }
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
                    let use_sp = plan.single_transaction;
                    if use_sp {
                        conn.execute_batch("SAVEPOINT manta_imp_batch")
                            .map_err(|e| {
                                rollback_if_in_tx(conn);
                                db_err(e)
                            })?;
                    }
                    match exec_sqlite_batch(conn, schema, &plan.target_table, &plan.columns, slice)
                    {
                        Ok(()) => {
                            if use_sp {
                                conn.execute_batch("RELEASE SAVEPOINT manta_imp_batch")
                                    .map_err(|e| {
                                        rollback_if_in_tx(conn);
                                        db_err(e)
                                    })?;
                            }
                            let n = slice.len() as u64;
                            let last_rn = slice.last().map_or(0, |r| r.row_number);
                            total_inserted += n;
                            if progress_tx
                                .blocking_send(RowImportProgress {
                                    inserted: n,
                                    failed: Vec::new(),
                                    last_row_number: last_rn,
                                })
                                .is_err()
                            {
                                rollback_if_in_tx(conn);
                                return Err(MantaError::Cancelled);
                            }
                        }
                        Err(batch_err) => {
                            if is_interrupted(&batch_err) {
                                rollback_if_in_tx(conn);
                                return Err(MantaError::Cancelled);
                            }
                            if use_sp {
                                let _ = conn.execute_batch(
                                    "ROLLBACK TO SAVEPOINT manta_imp_batch; RELEASE SAVEPOINT manta_imp_batch;",
                                );
                            }
                            match plan.on_error {
                                RowErrorPolicy::Rollback => {
                                    let mut fatal = FailedRow {
                                        row_number: slice[0].row_number,
                                        error: batch_err.to_string(),
                                    };
                                    // Probe inside a savepoint to identify the exact failing row.
                                    if conn.execute_batch("SAVEPOINT manta_imp_probe").is_ok() {
                                        for row in slice {
                                            if let Err(e) = exec_sqlite_one(conn, &single_sql, row)
                                            {
                                                if is_interrupted(&e) {
                                                    rollback_if_in_tx(conn);
                                                    return Err(MantaError::Cancelled);
                                                }
                                                fatal = FailedRow {
                                                    row_number: row.row_number,
                                                    error: e.to_string(),
                                                };
                                                break;
                                            }
                                        }
                                        let _ = conn.execute_batch(
                                            "ROLLBACK TO SAVEPOINT manta_imp_probe; RELEASE SAVEPOINT manta_imp_probe;",
                                        );
                                    }
                                    rollback_if_in_tx(conn);
                                    return Ok(RowImportOutcome {
                                        inserted: 0,
                                        failed_count: 1,
                                        rolled_back: true,
                                        fatal_error: Some(fatal),
                                    });
                                }
                                RowErrorPolicy::StopKeep => {
                                    let mut batch_ok = 0u64;
                                    let mut last_rn = 0u64;
                                    for row in slice {
                                        match exec_sqlite_one(conn, &single_sql, row) {
                                            Ok(()) => {
                                                batch_ok += 1;
                                                last_rn = row.row_number;
                                                total_inserted += 1;
                                            }
                                            Err(e) => {
                                                if is_interrupted(&e) {
                                                    return Err(MantaError::Cancelled);
                                                }
                                                if batch_ok > 0 {
                                                    let _ = progress_tx.blocking_send(
                                                        RowImportProgress {
                                                            inserted: batch_ok,
                                                            failed: Vec::new(),
                                                            last_row_number: last_rn,
                                                        },
                                                    );
                                                }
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
                                            .blocking_send(RowImportProgress {
                                                inserted: batch_ok,
                                                failed: Vec::new(),
                                                last_row_number: last_rn,
                                            })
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
                                        if use_sp
                                            && let Err(e) =
                                                conn.execute_batch("SAVEPOINT manta_imp_row")
                                        {
                                            rollback_if_in_tx(conn);
                                            return Err(db_err(e));
                                        }
                                        match exec_sqlite_one(conn, &single_sql, row) {
                                            Ok(()) => {
                                                if use_sp
                                                    && let Err(e) = conn.execute_batch(
                                                        "RELEASE SAVEPOINT manta_imp_row",
                                                    )
                                                {
                                                    rollback_if_in_tx(conn);
                                                    return Err(db_err(e));
                                                }
                                                batch_ok += 1;
                                                total_inserted += 1;
                                            }
                                            Err(e) => {
                                                if is_interrupted(&e) {
                                                    rollback_if_in_tx(conn);
                                                    return Err(MantaError::Cancelled);
                                                }
                                                if use_sp {
                                                    let _ = conn.execute_batch(
                                                        "ROLLBACK TO SAVEPOINT manta_imp_row; RELEASE SAVEPOINT manta_imp_row;",
                                                    );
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
                                        .blocking_send(RowImportProgress {
                                            inserted: batch_ok,
                                            failed: failed_rows,
                                            last_row_number: last_rn,
                                        })
                                        .is_err()
                                    {
                                        rollback_if_in_tx(conn);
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

fn sqlite_import_sql(
    conn: &Connection,
    single_transaction: bool,
    continue_on_error: bool,
    rx: &mut tokio::sync::mpsc::Receiver<SqlStreamMsg>,
    progress_tx: &tokio::sync::mpsc::Sender<SqlImportProgress>,
) -> Result<SqlImportOutcome> {
    if single_transaction {
        conn.execute_batch("BEGIN IMMEDIATE").map_err(db_err)?;
    }

    let mut executed = 0u64;
    let mut failed_count = 0u64;

    loop {
        match rx.blocking_recv() {
            None => {
                rollback_if_in_tx(conn);
                return Err(MantaError::Cancelled);
            }
            Some(SqlStreamMsg::Finish) => {
                if single_transaction {
                    conn.execute_batch("COMMIT").map_err(|e| {
                        rollback_if_in_tx(conn);
                        db_err(e)
                    })?;
                }
                if !conn.is_autocommit() {
                    rollback_if_in_tx(conn);
                    return Err(MantaError::QueryRejected(
                        "SQL script left a transaction open".into(),
                    ));
                }
                return Ok(SqlImportOutcome {
                    executed,
                    failed_count,
                    rolled_back: false,
                    fatal_error: None,
                });
            }
            Some(SqlStreamMsg::Statement(SqlChunk { index, line, sql })) => {
                match conn.execute_batch(&sql) {
                    Ok(()) => {
                        executed += 1;
                        if progress_tx
                            .blocking_send(SqlImportProgress {
                                executed: 1,
                                failed: None,
                            })
                            .is_err()
                        {
                            rollback_if_in_tx(conn);
                            return Err(MantaError::Cancelled);
                        }
                    }
                    Err(e) => {
                        if is_interrupted(&e) {
                            rollback_if_in_tx(conn);
                            return Err(MantaError::Cancelled);
                        }
                        let failed = FailedStatement {
                            index,
                            line,
                            snippet: sql_snippet(&sql),
                            error: e.to_string(),
                        };
                        if continue_on_error && !single_transaction {
                            failed_count += 1;
                            if progress_tx
                                .blocking_send(SqlImportProgress {
                                    executed: 0,
                                    failed: Some(failed),
                                })
                                .is_err()
                            {
                                rollback_if_in_tx(conn);
                                return Err(MantaError::Cancelled);
                            }
                        } else {
                            let rolled_back = single_transaction || !conn.is_autocommit();
                            rollback_if_in_tx(conn);
                            return Ok(SqlImportOutcome {
                                executed: if rolled_back { 0 } else { executed },
                                failed_count: failed_count + 1,
                                rolled_back,
                                fatal_error: Some(failed),
                            });
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};

    #[tokio::test]
    async fn sqlite_regexp_matches_and_handles_invalid_pattern() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("regexp.sqlite");
        let mut cfg = ConnectionConfig::new("test", EngineKind::Sqlite, EnvTag::Local);
        cfg.file_path = Some(db_path);
        let driver = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
            .await
            .unwrap();

        driver
            .execute_write(
                "main",
                "CREATE TABLE t (s TEXT);
                 INSERT INTO t VALUES ('Alice'), ('bob'), (NULL);",
            )
            .await
            .unwrap();

        let res = driver
            .execute_read("main", "SELECT s FROM t WHERE s REGEXP '^ali'", None)
            .await
            .unwrap();
        assert_eq!(res.rows, vec![vec![Value::Text("Alice".into())]]);

        let err = driver
            .execute_read("main", "SELECT s FROM t WHERE s REGEXP '[unclosed'", None)
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Driver(_)));
    }
}
