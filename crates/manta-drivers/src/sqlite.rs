//! SQLite driver (rusqlite on `spawn_blocking`, one connection per driver).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, ColumnOrigin, DataModel, DriverAdapter, DriverCapabilities,
    ForeignKeyInfo, IndexInfo, ObjectSchema, PageRequest, QueryResult, ReadBatch, ReadSource,
    ReferencingKey, RowMutation, SchemaSummary, Value,
};
use manta_core::{MantaError, Result};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, params_from_iter};

use crate::sql_util::{
    build_delete_sql_in, build_edit_sql_in, build_insert_sql_in, build_page_sql_in,
    build_select_sql_in, quote_ident,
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
                    && matches!(name.as_str(), "journal_mode" | "foreign_keys");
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

pub struct SqliteDriver {
    conn: Arc<Mutex<Option<Connection>>>,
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

impl SqliteDriver {
    /// Opens the database at `cfg.file_path` (`:memory:` allowed).
    pub async fn connect(cfg: &ConnectionConfig, secrets: &ResolvedSecrets) -> Result<Self> {
        let path = cfg
            .file_path
            .clone()
            .ok_or_else(|| MantaError::Connection("sqlite connection has no file path".into()))?;
        let key = secrets.sqlcipher_key.clone();
        tokio::task::spawn_blocking(move || {
            let conn = Connection::open(&path)
                .map_err(|e| MantaError::Connection(format!("open {}: {e}", path.display())))?;
            conn.busy_timeout(std::time::Duration::from_secs(5))
                .map_err(db_err)?;
            apply_key(&conn, key.as_deref())?;
            // Fail now (not on first query) if the file is not a usable database.
            conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
                .map_err(|e| MantaError::Connection(format!("not a usable database: {e}")))?;
            Ok(Self {
                conn: Arc::new(Mutex::new(Some(conn))),
            })
        })
        .await
        .map_err(|e| MantaError::Connection(format!("open task failed: {e}")))?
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
                let mut page = run_query(conn, &sql, None)?;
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
                sort.as_ref(),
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
        self.with_conn(move |conn| {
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
        .await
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
        self.with_conn(move |conn| {
            // Dropping `tx` on error rolls everything back.
            let tx = conn.transaction().map_err(db_err)?;
            let mut affected = 0u64;
            for mutation in &mutations {
                match mutation {
                    RowMutation::Update(edit) => {
                        let sql = build_edit_sql_in(ENGINE, schema_of(&database), &table, edit)?;
                        let params = std::iter::once(&edit.new_value)
                            .chain(edit.primary_key.iter().map(|(_, v)| v))
                            .map(to_sql);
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
                        let params = delete.primary_key.iter().map(|(_, v)| to_sql(v));
                        affected +=
                            tx.execute(&sql, params_from_iter(params)).map_err(db_err)? as u64;
                    }
                }
            }
            tx.commit().map_err(db_err)?;
            Ok(affected)
        })
        .await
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
