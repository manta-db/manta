//! DuckDB driver (embedded `duckdb` on `spawn_blocking`, one connection per driver).
//!
//! A DuckDB schema plays the role of a "database" in Manta, like MySQL: `list_databases`
//! returns the schemas of the opened file and objects are bare table names.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use duckdb::types::{TimeUnit, Value as DValue};
use duckdb::{Config, Connection, InterruptHandle, Statement, params_from_iter};
use manta_core::classifier::QueryClassifier;
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, FailedRow, FailedStatement,
    ForeignKeyInfo, ImportBatchMsg, ImportedRow, IndexInfo, ObjectSchema, PageRequest, QueryResult,
    ReadBatch, ReadSource, ReferencingKey, RoutineDefinition, RoutineInfo, RoutineKind,
    RowErrorPolicy, RowImportOutcome, RowImportPlan, RowImportProgress, RowMutation, SchemaSummary,
    ScriptRunResult, ScriptStatementOutcome, SqlChunk, SqlImportOutcome, SqlImportProgress,
    SqlStreamMsg, Value, script_sql_preview,
};
use manta_core::{MantaError, Result};

use crate::sql_util::{
    batch_row_cap, build_batch_insert_sql_in, build_delete_sql_in, build_edit_sql_in,
    build_insert_sql_in, build_page_sql_in, build_select_sql_in, delete_bind_values,
    edit_bind_values, quote_qualified,
};

const ENGINE: EngineKind = EngineKind::DuckDb;

fn db_err(e: duckdb::Error) -> MantaError {
    if is_interrupted(&e) {
        MantaError::Cancelled
    } else {
        MantaError::Driver(e.to_string())
    }
}

fn is_interrupted(e: &duckdb::Error) -> bool {
    e.to_string().contains("INTERRUPT Error")
}

/// Makes `schema` the default for unqualified names, like MySQL's `USE`.
fn use_schema(conn: &Connection, schema: &str) -> Result<()> {
    conn.execute_batch(&format!("SET schema = '{}'", schema.replace('\'', "''")))
        .map_err(db_err)
}

/// Ends any open transaction; a no-op error when none is open.
fn rollback_if_in_tx(conn: &Connection) {
    let _ = conn.execute_batch("ROLLBACK");
}

/// Whether a transaction (possibly aborted) is open. duckdb-rs's `is_autocommit` always
/// returns true and the C API has no equivalent, so probe: `BEGIN` fails only inside one.
fn in_transaction(conn: &Connection) -> bool {
    match conn.execute_batch("BEGIN TRANSACTION") {
        Ok(()) => {
            rollback_if_in_tx(conn);
            false
        }
        Err(_) => true,
    }
}

fn to_duck(v: &Value) -> DValue {
    match v {
        Value::Null => DValue::Null,
        Value::Bool(b) => DValue::Boolean(*b),
        Value::Int(i) => DValue::BigInt(*i),
        Value::Float(f) => DValue::Double(*f),
        Value::Text(s) => DValue::Text(s.clone()),
        Value::Bytes(b) => DValue::Blob(b.clone()),
        Value::Json(j) => DValue::Text(j.to_string()),
    }
}

fn int_or_text<T: TryInto<i64> + ToString + Copy>(n: T) -> Value {
    n.try_into()
        .map_or_else(|_| Value::Text(n.to_string()), Value::Int)
}

fn micros(unit: TimeUnit, v: i64) -> i64 {
    match unit {
        TimeUnit::Second => v.saturating_mul(1_000_000),
        TimeUnit::Millisecond => v.saturating_mul(1_000),
        TimeUnit::Microsecond => v,
        TimeUnit::Nanosecond => v / 1_000,
    }
}

/// Dates and times as ISO 8601 text; nested values (LIST, STRUCT, MAP, …) as JSON.
fn from_duck(v: DValue) -> Value {
    match v {
        DValue::Null => Value::Null,
        DValue::Boolean(b) => Value::Bool(b),
        DValue::TinyInt(i) => Value::Int(i.into()),
        DValue::SmallInt(i) => Value::Int(i.into()),
        DValue::Int(i) => Value::Int(i.into()),
        DValue::BigInt(i) => Value::Int(i),
        DValue::UTinyInt(i) => Value::Int(i.into()),
        DValue::USmallInt(i) => Value::Int(i.into()),
        DValue::UInt(i) => Value::Int(i.into()),
        DValue::UBigInt(i) => int_or_text(i),
        DValue::HugeInt(i) => int_or_text(i),
        DValue::UHugeInt(i) => int_or_text(i),
        DValue::Float(f) => Value::Float(f.into()),
        DValue::Double(f) => Value::Float(f),
        DValue::Decimal(d) => Value::Text(d.to_string()),
        DValue::Text(s) | DValue::Enum(s) => Value::Text(s),
        DValue::Blob(b) | DValue::Geometry(b) => Value::Bytes(b),
        DValue::Timestamp(unit, v) => chrono::DateTime::from_timestamp_micros(micros(unit, v))
            .map_or(Value::Null, |t| {
                Value::Text(t.naive_utc().format("%Y-%m-%d %H:%M:%S%.f").to_string())
            }),
        DValue::Date32(days) => chrono::NaiveDate::from_num_days_from_ce_opt(719_163 + days)
            .map_or(Value::Null, |d| Value::Text(d.to_string())),
        DValue::Time64(unit, v) => {
            let us = micros(unit, v);
            chrono::NaiveTime::from_num_seconds_from_midnight_opt(
                (us / 1_000_000) as u32,
                (us % 1_000_000) as u32 * 1_000,
            )
            .map_or(Value::Null, |t| {
                Value::Text(t.format("%H:%M:%S%.f").to_string())
            })
        }
        DValue::Interval {
            months,
            days,
            nanos,
        } => Value::Text(format!(
            "{months} months {days} days {} seconds",
            nanos as f64 / 1e9
        )),
        nested => Value::Json(to_json(nested)),
    }
}

fn to_json(v: DValue) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        DValue::List(xs) | DValue::Array(xs) => J::Array(xs.into_iter().map(to_json).collect()),
        DValue::Struct(fields) => J::Object(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), to_json(v.clone())))
                .collect(),
        ),
        DValue::Map(entries) => J::Object(
            entries
                .iter()
                .map(|(k, v)| (json_key(to_json(k.clone())), to_json(v.clone())))
                .collect(),
        ),
        DValue::Union(v) => to_json(*v),
        scalar => match from_duck(scalar) {
            Value::Null => J::Null,
            Value::Bool(b) => J::Bool(b),
            Value::Int(i) => J::from(i),
            Value::Float(f) => serde_json::Number::from_f64(f).map_or(J::Null, J::Number),
            Value::Text(s) => J::String(s),
            Value::Bytes(b) => J::String(b.iter().map(|x| format!("{x:02x}")).collect()),
            Value::Json(j) => j,
        },
    }
}

fn json_key(k: serde_json::Value) -> String {
    match k {
        serde_json::Value::String(s) => s,
        other => other.to_string(),
    }
}

fn type_name(stmt: &Statement<'_>, i: usize) -> String {
    format!("{:?}", stmt.column_logical_type(i).id()).to_uppercase()
}

/// Runs `stmt`, passes its columns to `on_columns`, then each row to `on_row`. Either
/// callback returning `false` stops the read early.
fn read_rows(
    stmt: &mut Statement<'_>,
    on_columns: impl FnOnce(Vec<ColumnInfo>) -> bool,
    mut on_row: impl FnMut(Vec<Value>) -> bool,
) -> Result<()> {
    let mut rows = stmt.query([]).map_err(db_err)?;
    // DuckDB only knows column names once the statement has run.
    let columns: Vec<ColumnInfo> = rows.as_ref().map_or_else(Vec::new, |s| {
        s.column_names()
            .into_iter()
            .enumerate()
            .map(|(i, name)| ColumnInfo {
                name,
                data_type: type_name(s, i),
                nullable: true,
                ..Default::default()
            })
            .collect()
    });
    let width = columns.len();
    if !on_columns(columns) {
        return Ok(());
    }
    while let Some(row) = rows.next().map_err(db_err)? {
        let mut out = Vec::with_capacity(width);
        for i in 0..width {
            out.push(from_duck(row.get_ref(i).map_err(db_err)?.to_owned()));
        }
        if !on_row(out) {
            break;
        }
    }
    Ok(())
}

fn run_query(conn: &Connection, sql: &str, limit: Option<usize>) -> Result<QueryResult> {
    let start = Instant::now();
    let mut stmt = conn.prepare(sql).map_err(db_err)?;
    let mut result = QueryResult::default();
    read_rows(
        &mut stmt,
        |cols| {
            result.columns = cols;
            true
        },
        |row| {
            if limit.is_some_and(|l| result.rows.len() >= l) {
                result.truncated = true;
                return false;
            }
            result.rows.push(row);
            true
        },
    )?;
    result.execution_time_ms = start.elapsed().as_millis() as u64;
    Ok(result)
}

/// Runs `f` inside a `READ ONLY` transaction, so DuckDB itself rejects any write.
fn read_only<T>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    conn.execute_batch("BEGIN TRANSACTION READ ONLY")
        .map_err(db_err)?;
    let out = f(conn);
    rollback_if_in_tx(conn);
    out
}

fn text_list(v: DValue) -> Vec<String> {
    match v {
        DValue::List(xs) => xs
            .into_iter()
            .filter_map(|x| match x {
                DValue::Text(s) => Some(s),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `CREATE MACRO <schema>.<name>(<params>) AS <body>` / `… AS TABLE <body>` for table macros.
fn compose_macro_ddl(
    schema: &str,
    name: &str,
    params: &[String],
    body: &str,
    table_macro: bool,
) -> String {
    let target = quote_qualified(ENGINE, Some(schema), name);
    let table = if table_macro { "TABLE " } else { "" };
    format!(
        "CREATE MACRO {target}({}) AS {table}{body}",
        params.join(", ")
    )
}

/// A row of `duckdb_constraints()`: type, name, columns, referenced table and columns.
type ConstraintRow = (
    String,
    Option<String>,
    Vec<String>,
    Option<String>,
    Vec<String>,
);

fn constraints(conn: &Connection, schema: &str, table: &str) -> Result<Vec<ConstraintRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT constraint_type, constraint_name, constraint_column_names, \
             referenced_table, referenced_column_names FROM duckdb_constraints() \
             WHERE database_name = current_database() AND schema_name = ? AND table_name = ? \
             AND constraint_type IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY') \
             ORDER BY constraint_index",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map([schema, table], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                text_list(r.get_ref(2)?.to_owned()),
                r.get::<_, Option<String>>(3)?,
                text_list(r.get_ref(4)?.to_owned()),
            ))
        })
        .map_err(db_err)?
        .collect::<duckdb::Result<_>>()
        .map_err(db_err)?;
    Ok(rows)
}

fn object_schema(
    conn: &Connection,
    schema: &str,
    name: &str,
    kind: String,
) -> Result<ObjectSchema> {
    let mut stmt = conn
        .prepare(
            "SELECT column_name, data_type, is_nullable, column_default FROM duckdb_columns() \
             WHERE database_name = current_database() AND schema_name = ? AND table_name = ? \
             ORDER BY column_index",
        )
        .map_err(db_err)?;
    let mut columns: Vec<ColumnInfo> = stmt
        .query_map([schema, name], |r| {
            Ok(ColumnInfo {
                name: r.get(0)?,
                data_type: r.get(1)?,
                nullable: r.get(2)?,
                default_value: r.get(3)?,
                ..Default::default()
            })
        })
        .map_err(db_err)?
        .collect::<duckdb::Result<_>>()
        .map_err(db_err)?;

    let mut indexes = Vec::new();
    let mut foreign_keys = Vec::new();
    for (kind, cname, cols, ref_table, ref_cols) in constraints(conn, schema, name)? {
        match kind.as_str() {
            "FOREIGN KEY" => foreign_keys.push(ForeignKeyInfo {
                name: cname,
                columns: cols,
                referenced_table: ref_table.unwrap_or_default(),
                referenced_columns: ref_cols,
                referenced_database: None,
                on_delete: None,
                on_update: None,
            }),
            _ => {
                let is_primary = kind == "PRIMARY KEY";
                if is_primary {
                    for c in columns.iter_mut().filter(|c| cols.contains(&c.name)) {
                        c.is_primary_key = true;
                    }
                }
                indexes.push(IndexInfo {
                    name: cname.clone().unwrap_or_default(),
                    columns: cols,
                    is_unique: true,
                    is_primary,
                    constraint_name: cname,
                    is_immutable: false,
                    ..Default::default()
                });
            }
        }
    }

    // shortcut: expression indexes list their expression text as a "column"; fine for display.
    let mut stmt = conn
        .prepare(
            "SELECT index_name, is_unique, expressions FROM duckdb_indexes() \
             WHERE database_name = current_database() AND schema_name = ? AND table_name = ? \
             ORDER BY index_name",
        )
        .map_err(db_err)?;
    let explicit = stmt
        .query_map([schema, name], |r| {
            let exprs: String = r.get(2)?;
            Ok(IndexInfo {
                name: r.get(0)?,
                columns: exprs
                    .trim_matches(|c| c == '[' || c == ']')
                    .split(", ")
                    .map(|c| c.trim_matches('"').to_string())
                    .filter(|c| !c.is_empty())
                    .collect(),
                is_unique: r.get(1)?,
                is_primary: false,
                constraint_name: None,
                is_immutable: false,
                ..Default::default()
            })
        })
        .map_err(db_err)?
        .collect::<duckdb::Result<Vec<_>>>()
        .map_err(db_err)?;
    indexes.extend(explicit);

    Ok(ObjectSchema {
        name: name.to_string(),
        schema: Some(schema.to_string()),
        kind,
        columns,
        indexes,
        foreign_keys,
    })
}

fn insert_rows(
    conn: &Connection,
    schema: Option<&str>,
    plan: &RowImportPlan,
    rows: &[ImportedRow],
) -> Result<()> {
    let sql = build_batch_insert_sql_in(
        ENGINE,
        schema,
        &plan.target_table,
        &plan.columns,
        rows.len(),
    )?;
    let params: Vec<DValue> = rows
        .iter()
        .flat_map(|r| r.values.iter().map(to_duck))
        .collect();
    conn.prepare_cached(&sql)
        .and_then(|mut s| s.execute(params_from_iter(params)))
        .map_err(db_err)?;
    Ok(())
}

/// Each row in its own throwaway transaction: finds the row that fails without keeping any.
fn probe_failing_row(conn: &Connection, one_sql: &str, rows: &[ImportedRow]) -> Option<FailedRow> {
    rows.iter().find_map(|row| {
        conn.execute_batch("BEGIN TRANSACTION").ok()?;
        let res = conn
            .prepare_cached(one_sql)
            .and_then(|mut s| s.execute(params_from_iter(row.values.iter().map(to_duck))));
        rollback_if_in_tx(conn);
        res.err().map(|e| FailedRow {
            row_number: row.row_number,
            error: e.to_string(),
        })
    })
}

fn duck_import_rows(
    conn: &Connection,
    database: &str,
    plan: &RowImportPlan,
    rx: &mut tokio::sync::mpsc::Receiver<ImportBatchMsg>,
    progress_tx: &tokio::sync::mpsc::Sender<RowImportProgress>,
) -> Result<RowImportOutcome> {
    let single = plan.single_transaction;
    // DuckDB has no savepoints: one failed insert aborts the whole transaction.
    if single && plan.on_error == RowErrorPolicy::Skip {
        return Err(MantaError::QueryRejected(
            "DuckDB cannot skip failed rows inside one transaction; turn off the single \
             transaction option to skip them"
                .into(),
        ));
    }
    let schema = Some(database);
    let cap = batch_row_cap(ENGINE, plan.columns.len(), 500);
    let one_sql = build_batch_insert_sql_in(ENGINE, schema, &plan.target_table, &plan.columns, 1)?;
    if single {
        conn.execute_batch("BEGIN TRANSACTION").map_err(db_err)?;
    }
    if let Some(ddl) = &plan.create_table_sql
        && let Err(e) = conn.execute_batch(ddl)
    {
        rollback_if_in_tx(conn);
        return Err(db_err(e));
    }

    let (mut inserted, mut failed_count) = (0u64, 0u64);
    loop {
        let batch = match rx.blocking_recv() {
            None => {
                rollback_if_in_tx(conn);
                return Err(MantaError::Cancelled);
            }
            Some(ImportBatchMsg::Finish) => {
                if single {
                    conn.execute_batch("COMMIT").map_err(|e| {
                        rollback_if_in_tx(conn);
                        db_err(e)
                    })?;
                }
                return Ok(RowImportOutcome {
                    inserted,
                    failed_count,
                    rolled_back: false,
                    fatal_error: None,
                });
            }
            Some(ImportBatchMsg::Batch(rows)) => rows,
        };
        for slice in batch.chunks(cap) {
            let mut step = RowImportProgress {
                inserted: 0,
                failed: Vec::new(),
                last_row_number: slice.last().map_or(0, |r| r.row_number),
            };
            match insert_rows(conn, schema, plan, slice) {
                Ok(()) => step.inserted = slice.len() as u64,
                Err(MantaError::Cancelled) => {
                    rollback_if_in_tx(conn);
                    return Err(MantaError::Cancelled);
                }
                Err(e) if single => {
                    rollback_if_in_tx(conn);
                    let fatal = probe_failing_row(conn, &one_sql, slice).unwrap_or(FailedRow {
                        row_number: slice[0].row_number,
                        error: e.to_string(),
                    });
                    return Ok(RowImportOutcome {
                        inserted: 0,
                        failed_count: 1,
                        rolled_back: true,
                        fatal_error: Some(fatal),
                    });
                }
                Err(_) => {
                    // Autocommit: retry the slice row by row so the good rows are kept.
                    for row in slice {
                        let res = conn.prepare_cached(&one_sql).and_then(|mut s| {
                            s.execute(params_from_iter(row.values.iter().map(to_duck)))
                        });
                        match res {
                            Ok(_) => step.inserted += 1,
                            Err(e) if is_interrupted(&e) => return Err(MantaError::Cancelled),
                            Err(e) => {
                                let failed = FailedRow {
                                    row_number: row.row_number,
                                    error: e.to_string(),
                                };
                                if plan.on_error == RowErrorPolicy::Skip {
                                    step.failed.push(failed);
                                    continue;
                                }
                                if step.inserted > 0 {
                                    let _ = progress_tx.blocking_send(RowImportProgress {
                                        inserted: step.inserted,
                                        failed: Vec::new(),
                                        last_row_number: row.row_number.saturating_sub(1),
                                    });
                                }
                                return Ok(RowImportOutcome {
                                    inserted: inserted + step.inserted,
                                    failed_count: failed_count + 1,
                                    rolled_back: false,
                                    fatal_error: Some(failed),
                                });
                            }
                        }
                    }
                }
            }
            inserted += step.inserted;
            failed_count += step.failed.len() as u64;
            if progress_tx.blocking_send(step).is_err() {
                rollback_if_in_tx(conn);
                return Err(MantaError::Cancelled);
            }
        }
    }
}

fn sql_snippet(sql: &str) -> String {
    let line = sql.lines().next().unwrap_or("").trim();
    match line.char_indices().nth(120) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_string(),
    }
}

fn duck_import_sql(
    conn: &Connection,
    single_transaction: bool,
    continue_on_error: bool,
    rx: &mut tokio::sync::mpsc::Receiver<SqlStreamMsg>,
    progress_tx: &tokio::sync::mpsc::Sender<SqlImportProgress>,
) -> Result<SqlImportOutcome> {
    if single_transaction {
        conn.execute_batch("BEGIN TRANSACTION").map_err(db_err)?;
    }
    let (mut executed, mut failed_count) = (0u64, 0u64);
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
                } else if in_transaction(conn) {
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
                let progress = match conn.execute_batch(&sql) {
                    Ok(()) => {
                        executed += 1;
                        SqlImportProgress {
                            executed: 1,
                            failed: None,
                        }
                    }
                    Err(e) if is_interrupted(&e) => {
                        rollback_if_in_tx(conn);
                        return Err(MantaError::Cancelled);
                    }
                    Err(e) => {
                        failed_count += 1;
                        let failed = FailedStatement {
                            index,
                            line,
                            snippet: sql_snippet(&sql),
                            error: e.to_string(),
                        };
                        if !(continue_on_error && !single_transaction) {
                            let rolled_back = single_transaction || in_transaction(conn);
                            rollback_if_in_tx(conn);
                            return Ok(SqlImportOutcome {
                                executed,
                                failed_count,
                                rolled_back,
                                fatal_error: Some(failed),
                            });
                        }
                        SqlImportProgress {
                            executed: 0,
                            failed: Some(failed),
                        }
                    }
                };
                if progress_tx.blocking_send(progress).is_err() {
                    rollback_if_in_tx(conn);
                    return Err(MantaError::Cancelled);
                }
            }
        }
    }
}

/// Interrupts the running statement when dropped while armed: the caller's future was dropped.
struct CancelOnDrop {
    flag: Arc<AtomicBool>,
    interrupt: Arc<InterruptHandle>,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, Ordering::SeqCst);
            self.interrupt.interrupt();
        }
    }
}

pub struct DuckDbDriver {
    conn: Arc<Mutex<Option<Connection>>>,
    interrupt: Arc<InterruptHandle>,
}

impl DuckDbDriver {
    /// Opens (or creates) the DuckDB file at `cfg.file_path` (`:memory:` allowed).
    ///
    /// External access is off: queries cannot read or write other files, attach databases
    /// or download extensions, so a read-only agent cannot use `read_text('~/.ssh/…')`.
    pub async fn connect(cfg: &ConnectionConfig, _secrets: &ResolvedSecrets) -> Result<Self> {
        let path = cfg
            .file_path
            .clone()
            .ok_or_else(|| MantaError::Connection("duckdb connection has no file path".into()))?;
        let conn = tokio::task::spawn_blocking(move || {
            let config = Config::default()
                .enable_external_access(false)
                .and_then(|c| c.enable_autoload_extension(false))
                .map_err(|e| MantaError::Connection(e.to_string()))?;
            let open = if path.as_os_str() == ":memory:" {
                Connection::open_in_memory_with_flags(config)
            } else {
                Connection::open_with_flags(&path, config)
            };
            open.map_err(|e| MantaError::Connection(format!("open {}: {e}", path.display())))
        })
        .await
        .map_err(|e| MantaError::Connection(format!("open task failed: {e}")))??;
        Ok(Self {
            interrupt: conn.interrupt_handle(),
            conn: Arc::new(Mutex::new(Some(conn))),
        })
    }

    /// Runs `f` on the connection in a blocking task. Dropping the returned future (the caller
    /// cancelled) interrupts the statement that is running.
    async fn with_conn<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slot = self.conn.clone();
        let flag = Arc::new(AtomicBool::new(false));
        let mut guard = CancelOnDrop {
            flag: flag.clone(),
            interrupt: self.interrupt.clone(),
            armed: true,
        };
        let out = tokio::task::spawn_blocking(move || {
            let mut locked = slot.lock().unwrap_or_else(|e| e.into_inner());
            let conn = locked
                .as_mut()
                .ok_or_else(|| MantaError::Connection("connection is closed".into()))?;
            if flag.load(Ordering::SeqCst) {
                return Err(MantaError::Cancelled);
            }
            f(conn)
        })
        .await
        .map_err(|e| MantaError::Driver(format!("blocking task failed: {e}")))?;
        guard.armed = false;
        out
    }
}

#[async_trait]
impl DriverAdapter for DuckDbDriver {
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
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT schema_name FROM duckdb_schemas() \
                     WHERE database_name = current_database() \
                     AND schema_name NOT IN ('information_schema', 'pg_catalog') \
                     ORDER BY schema_name <> 'main', schema_name",
                )
                .map_err(db_err)?;
            stmt.query_map([], |r| r.get(0))
                .map_err(db_err)?
                .collect::<duckdb::Result<_>>()
                .map_err(db_err)
        })
        .await
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let database = database.to_string();
        let object = object.map(str::to_string);
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT name, kind FROM ( \
                       SELECT table_name AS name, 'table' AS kind FROM duckdb_tables() \
                       WHERE database_name = current_database() AND schema_name = $1 \
                       UNION ALL \
                       SELECT view_name, 'view' FROM duckdb_views() \
                       WHERE database_name = current_database() AND schema_name = $1 \
                       AND NOT internal) \
                     WHERE $2 IS NULL OR lower(name) = lower($2) ORDER BY name",
                )
                .map_err(db_err)?;
            let names: Vec<(String, String)> = stmt
                .query_map(duckdb::params![database, object], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .map_err(db_err)?
                .collect::<duckdb::Result<_>>()
                .map_err(db_err)?;
            if let Some(o) = &object
                && names.is_empty()
            {
                return Err(MantaError::Driver(format!("object not found: {o}")));
            }
            let objects = names
                .into_iter()
                .map(|(name, kind)| object_schema(conn, &database, &name, kind))
                .collect::<Result<_>>()?;
            Ok(SchemaSummary { database, objects })
        })
        .await
    }

    async fn view_definition(
        &self,
        database: &str,
        schema: Option<&str>,
        name: &str,
    ) -> Result<Option<String>> {
        let schema_name = schema
            .filter(|s| !s.is_empty())
            .unwrap_or(database)
            .to_string();
        let name = name.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT sql FROM duckdb_views() \
                 WHERE database_name = current_database() AND schema_name = ? \
                 AND view_name = ? AND NOT internal AND NOT temporary",
                [&schema_name, &name],
                |r| r.get::<_, Option<String>>(0),
            )
            .or_else(|e| match e {
                duckdb::Error::QueryReturnedNoRows => Ok(None),
                e => Err(db_err(e)),
            })
        })
        .await
    }

    async fn list_routines(&self, database: &str) -> Result<Vec<RoutineInfo>> {
        let database = database.to_string();
        self.with_conn(move |conn| {
            let info = |kind, name: String, signature| RoutineInfo {
                kind,
                schema: Some(database.clone()),
                name,
                signature,
                table: None,
            };
            let mut out = Vec::new();
            let mut stmt = conn
                .prepare(
                    "SELECT sequence_name FROM duckdb_sequences() \
                     WHERE database_name = current_database() AND schema_name = ? \
                     AND NOT temporary ORDER BY sequence_name",
                )
                .map_err(db_err)?;
            let names = stmt
                .query_map([&database], |r| r.get::<_, String>(0))
                .map_err(db_err)?
                .collect::<duckdb::Result<Vec<_>>>()
                .map_err(db_err)?;
            out.extend(
                names
                    .into_iter()
                    .map(|n| info(RoutineKind::Sequence, n, None)),
            );
            let mut stmt = conn
                .prepare(
                    "SELECT function_name, parameters FROM duckdb_functions() \
                     WHERE database_name = current_database() AND schema_name = ? \
                     AND function_type IN ('macro', 'table_macro') AND NOT internal \
                     ORDER BY function_name",
                )
                .map_err(db_err)?;
            let mut macros = stmt
                .query_map([&database], |r| {
                    Ok((r.get::<_, String>(0)?, text_list(r.get_ref(1)?.to_owned())))
                })
                .map_err(db_err)?
                .collect::<duckdb::Result<Vec<_>>>()
                .map_err(db_err)?
                .into_iter()
                .map(|(n, p)| info(RoutineKind::Macro, n, Some(p.join(", "))))
                .collect::<Vec<_>>();
            macros.sort_by(|a, b| (&a.name, &a.signature).cmp(&(&b.name, &b.signature)));
            out.extend(macros);
            Ok(out)
        })
        .await
    }

    async fn routine_definition(
        &self,
        database: &str,
        routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        let database = database.to_string();
        let routine = routine.clone();
        self.with_conn(move |conn| match routine.kind {
            RoutineKind::Sequence => {
                let row = conn
                    .query_row(
                        "SELECT sql, start_value, increment_by, last_value FROM duckdb_sequences() \
                         WHERE database_name = current_database() AND schema_name = ? \
                         AND sequence_name = ? AND NOT temporary",
                        [&database, &routine.name],
                        |r| {
                            Ok((
                                r.get::<_, Option<String>>(0)?,
                                r.get::<_, Option<i64>>(1)?,
                                r.get::<_, Option<i64>>(2)?,
                                r.get::<_, Option<i64>>(3)?,
                            ))
                        },
                    )
                    .map(Some)
                    .or_else(|e| match e {
                        duckdb::Error::QueryReturnedNoRows => Ok(None),
                        e => Err(db_err(e)),
                    })?;
                Ok(row.map(|(ddl, start, increment, last)| RoutineDefinition {
                    ddl,
                    properties: [
                        ("start", start),
                        ("increment", increment),
                        ("last value", last),
                    ]
                    .into_iter()
                    .filter_map(|(k, v)| Some((k.to_string(), v?.to_string())))
                    .collect(),
                }))
            }
            RoutineKind::Macro => {
                let mut stmt = conn
                    .prepare(
                        "SELECT parameters, macro_definition, function_type = 'table_macro' \
                         FROM duckdb_functions() \
                         WHERE database_name = current_database() AND schema_name = ? \
                         AND function_name = ? AND function_type IN ('macro', 'table_macro') \
                         AND NOT internal",
                    )
                    .map_err(db_err)?;
                let rows = stmt
                    .query_map([&database, &routine.name], |r| {
                        Ok((
                            text_list(r.get_ref(0)?.to_owned()),
                            r.get::<_, String>(1)?,
                            r.get::<_, bool>(2)?,
                        ))
                    })
                    .map_err(db_err)?
                    .collect::<duckdb::Result<Vec<_>>>()
                    .map_err(db_err)?;
                // Overloads share a name; the signature picks one.
                let row = rows.into_iter().find(|(params, _, _)| {
                    routine
                        .signature
                        .as_ref()
                        .is_none_or(|s| *s == params.join(", "))
                });
                Ok(row.map(|(params, body, table_macro)| RoutineDefinition {
                    ddl: Some(compose_macro_ddl(
                        &database,
                        &routine.name,
                        &params,
                        &body,
                        table_macro,
                    )),
                    properties: vec![
                        (
                            "type".to_string(),
                            if table_macro { "table macro" } else { "macro" }.to_string(),
                        ),
                        ("note".to_string(), "DuckDB does not report parameter defaults; check them before re-running".to_string()),
                    ],
                }))
            }
            _ => Ok(None),
        })
        .await
    }

    async fn referencing_keys(&self, database: &str, object: &str) -> Result<Vec<ReferencingKey>> {
        let database = database.to_string();
        let object = object.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT constraint_name, table_name, constraint_column_names, \
                     referenced_column_names FROM duckdb_constraints() \
                     WHERE database_name = current_database() AND schema_name = ? \
                     AND constraint_type = 'FOREIGN KEY' AND lower(referenced_table) = lower(?) \
                     ORDER BY table_name, constraint_index",
                )
                .map_err(db_err)?;
            stmt.query_map([&database, &object], |r| {
                Ok(ReferencingKey {
                    name: r.get(0)?,
                    table: r.get(1)?,
                    database: None,
                    columns: text_list(r.get_ref(2)?.to_owned()),
                    referenced_columns: text_list(r.get_ref(3)?.to_owned()),
                })
            })
            .map_err(db_err)?
            .collect::<duckdb::Result<_>>()
            .map_err(db_err)
        })
        .await
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let database = database.to_string();
        self.with_conn(move |conn| {
            // DuckDB tables have no row id the grid can use, so never ask for one.
            let req = PageRequest {
                include_row_id: false,
                ..req
            };
            let (sql, count_sql) = build_page_sql_in(ENGINE, Some(&database), &req);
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
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let database = database.to_string();
        let query = query.to_string();
        self.with_conn(move |conn| {
            use_schema(conn, &database)?;
            read_only(conn, |conn| run_query(conn, &query, limit))
        })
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
            } => build_select_sql_in(ENGINE, Some(database), &object, filter.as_deref(), &sort),
        };
        // `with_conn` runs on a blocking thread, so `blocking_send` is allowed here.
        self.with_conn(move |conn| {
            read_only(conn, |conn| {
                let mut stmt = conn.prepare(&sql).map_err(db_err)?;
                let mut sent = 0u64;
                let mut rows = Vec::with_capacity(batch);
                let mut open = true;
                read_rows(
                    &mut stmt,
                    |cols| tx.blocking_send(ReadBatch::Columns(cols)).is_ok(),
                    |row| {
                        rows.push(row);
                        if rows.len() < batch {
                            return true;
                        }
                        let full = std::mem::replace(&mut rows, Vec::with_capacity(batch));
                        let n = full.len() as u64;
                        open = tx.blocking_send(ReadBatch::Rows(full)).is_ok();
                        sent += n * u64::from(open);
                        open
                    },
                )?;
                if open && !rows.is_empty() {
                    let n = rows.len() as u64;
                    if tx.blocking_send(ReadBatch::Rows(rows)).is_ok() {
                        sent += n;
                    }
                }
                Ok(sent)
            })
        })
        .await
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let database = database.to_string();
        let statement = statement.to_string();
        self.with_conn(move |conn| {
            use_schema(conn, &database)?;
            let start = Instant::now();
            // `prepare` runs every statement but the last; `execute` runs the last one.
            // shortcut: rows_affected counts only the last statement of a batch.
            let res = conn.prepare(&statement).and_then(|mut s| s.execute([]));
            let affected = match res {
                Ok(n) => n as u64,
                Err(e) => {
                    rollback_if_in_tx(conn);
                    return Err(db_err(e));
                }
            };
            if in_transaction(conn) {
                rollback_if_in_tx(conn);
                return Err(MantaError::QueryRejected(
                    "statement left a transaction open".into(),
                ));
            }
            Ok(QueryResult {
                rows_affected: affected,
                execution_time_ms: start.elapsed().as_millis() as u64,
                ..Default::default()
            })
        })
        .await
    }

    async fn execute_script(
        &self,
        database: &str,
        statements: &[String],
        wrap_tx: bool,
        row_limit: Option<usize>,
    ) -> Result<ScriptRunResult> {
        let database = database.to_string();
        let statements = statements.to_vec();
        self.with_conn(move |conn| {
            use_schema(conn, &database)?;
            let start = Instant::now();
            if statements.iter().all(|s| s.trim().is_empty()) {
                return Ok(ScriptRunResult::default());
            }
            if wrap_tx {
                conn.execute_batch("BEGIN TRANSACTION").map_err(db_err)?;
            }
            let mut out = ScriptRunResult::default();
            for (idx, raw) in statements.iter().enumerate() {
                let sql = raw.trim();
                if sql.is_empty() {
                    continue;
                }
                let fail = |e: MantaError| match e {
                    MantaError::Cancelled => e,
                    e => MantaError::Driver(format!("Statement #{} failed: {e}", idx + 1)),
                };
                let stmt_start = Instant::now();
                // DuckDB reports a write's row count as a result row, so the classifier
                // decides whether a statement's rows are shown or counted.
                let res = if QueryClassifier::classify(ENGINE, sql).is_read_only() {
                    run_query(conn, sql, row_limit).map(|r| {
                        let elapsed_ms = r.execution_time_ms;
                        out.outcomes.push(ScriptStatementOutcome {
                            index: idx + 1,
                            sql_preview: script_sql_preview(sql),
                            rows_affected: 0,
                            execution_time_ms: elapsed_ms,
                            result: Some(r.clone()),
                        });
                        out.last_result = Some(r);
                    })
                } else {
                    conn.prepare(sql)
                        .and_then(|mut s| s.execute([]))
                        .map(|n| {
                            let affected = n as u64;
                            out.total_rows_affected += affected;
                            out.outcomes.push(ScriptStatementOutcome {
                                index: idx + 1,
                                sql_preview: script_sql_preview(sql),
                                rows_affected: affected,
                                execution_time_ms: stmt_start.elapsed().as_millis() as u64,
                                result: None,
                            });
                        })
                        .map_err(db_err)
                };
                if let Err(e) = res {
                    rollback_if_in_tx(conn);
                    return Err(fail(e));
                }
                out.statements_executed += 1;
            }
            if wrap_tx {
                conn.execute_batch("COMMIT").map_err(|e| {
                    rollback_if_in_tx(conn);
                    db_err(e)
                })?;
            } else if in_transaction(conn) {
                rollback_if_in_tx(conn);
                return Err(MantaError::QueryRejected(
                    "script left a transaction open".into(),
                ));
            }
            out.execution_time_ms = start.elapsed().as_millis() as u64;
            Ok(out)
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
            let schema = Some(database.as_str());
            let tx = conn.transaction().map_err(db_err)?;
            let mut affected = 0u64;
            for m in &mutations {
                let (sql, params): (String, Vec<DValue>) = match m {
                    RowMutation::Update(edit) => (
                        build_edit_sql_in(ENGINE, schema, &table, edit)?,
                        edit_bind_values(edit).into_iter().map(to_duck).collect(),
                    ),
                    RowMutation::Insert(insert) => (
                        build_insert_sql_in(ENGINE, schema, &table, insert),
                        insert.values.iter().map(|(_, v)| to_duck(v)).collect(),
                    ),
                    RowMutation::Delete(delete) => (
                        build_delete_sql_in(ENGINE, schema, &table, delete)?,
                        delete_bind_values(delete)
                            .into_iter()
                            .map(to_duck)
                            .collect(),
                    ),
                };
                affected += tx.execute(&sql, params_from_iter(params)).map_err(db_err)? as u64;
            }
            tx.commit().map_err(db_err)?;
            Ok(affected)
        })
        .await
    }

    async fn import_rows(
        &self,
        database: &str,
        plan: RowImportPlan,
        mut rx: tokio::sync::mpsc::Receiver<ImportBatchMsg>,
        progress_tx: tokio::sync::mpsc::Sender<RowImportProgress>,
    ) -> Result<RowImportOutcome> {
        let database = database.to_string();
        self.with_conn(move |conn| {
            // The new-table DDL is unqualified.
            use_schema(conn, &database)?;
            duck_import_rows(conn, &database, &plan, &mut rx, &progress_tx)
        })
        .await
    }

    async fn import_sql(
        &self,
        database: &str,
        single_transaction: bool,
        continue_on_error: bool,
        mut rx: tokio::sync::mpsc::Receiver<SqlStreamMsg>,
        progress_tx: tokio::sync::mpsc::Sender<SqlImportProgress>,
    ) -> Result<SqlImportOutcome> {
        let database = database.to_string();
        self.with_conn(move |conn| {
            use_schema(conn, &database)?;
            duck_import_sql(
                conn,
                single_transaction,
                continue_on_error,
                &mut rx,
                &progress_tx,
            )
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

/// Exports tabular `(columns, rows)` to Apache Parquet bytes using an embedded in-memory
fn load_tabular_into_duckdb(
    conn: &Connection,
    table: &str,
    columns: &[ColumnInfo],
    rows: &[Vec<Value>],
) -> std::io::Result<()> {
    use duckdb::types::Value as DuckVal;

    let col_defs: Vec<String> = if columns.is_empty() {
        vec!["\"col_0\" VARCHAR".to_string()]
    } else {
        columns
            .iter()
            .enumerate()
            .map(|(idx, col)| {
                let name = if col.name.trim().is_empty() {
                    format!("col_{idx}")
                } else {
                    col.name.clone()
                };
                let duck_ty = infer_duckdb_parquet_type(col, rows, idx);
                format!(
                    "{} {duck_ty}",
                    crate::sql_util::quote_ident(EngineKind::DuckDb, &name)
                )
            })
            .collect()
    };

    let q_table = crate::sql_util::quote_ident(EngineKind::DuckDb, table);
    let create_sql = format!("CREATE TABLE {q_table} ({})", col_defs.join(", "));
    conn.execute(&create_sql, [])
        .map_err(std::io::Error::other)?;

    if !columns.is_empty() && !rows.is_empty() {
        let mut appender = conn.appender(table).map_err(std::io::Error::other)?;
        let col_count = columns.len();
        for row in rows {
            let vals: Vec<DuckVal> = (0..col_count)
                .map(|i| match row.get(i) {
                    None | Some(Value::Null) => DuckVal::Null,
                    Some(Value::Bool(b)) => DuckVal::Boolean(*b),
                    Some(Value::Int(n)) => DuckVal::BigInt(*n),
                    Some(Value::Float(f)) => DuckVal::Double(*f),
                    Some(Value::Bytes(b)) => DuckVal::Blob(b.clone()),
                    Some(Value::Text(s)) => DuckVal::Text(s.clone()),
                    Some(Value::Json(j)) => DuckVal::Text(j.to_string()),
                })
                .collect();
            let refs: Vec<&dyn duckdb::ToSql> =
                vals.iter().map(|v| v as &dyn duckdb::ToSql).collect();
            appender
                .append_row(refs.as_slice())
                .map_err(std::io::Error::other)?;
        }
        appender.flush().map_err(std::io::Error::other)?;
    }
    Ok(())
}

/// Runs a read-only DuckDB SQL query over an in-memory tabular dataset exposed as table `"data"`.
pub fn query_tabular_with_duckdb(
    columns: &[ColumnInfo],
    rows: &[Vec<Value>],
    sql: &str,
    row_limit: Option<usize>,
) -> std::result::Result<QueryResult, String> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err("Enter a SQL query to run against table `data`.".into());
    }
    if !QueryClassifier::classify(ENGINE, trimmed).is_read_only() {
        return Err("Only read-only SQL queries (SELECT / WITH / EXPLAIN) are allowed in Data Files mode.".into());
    }
    let conn = Connection::open_in_memory().map_err(|e| format!("DuckDB init failed: {e}"))?;
    load_tabular_into_duckdb(&conn, "data", columns, rows)
        .map_err(|e| format!("Failed to load file into DuckDB: {e}"))?;
    run_query(&conn, trimmed, row_limit).map_err(|e| e.to_string())
}

/// DuckDB instance (`COPY ... TO ... (FORMAT PARQUET)`).
pub fn write_parquet_bytes(columns: &[ColumnInfo], rows: &[Vec<Value>]) -> std::io::Result<Vec<u8>> {
    let conn = Connection::open_in_memory().map_err(std::io::Error::other)?;
    load_tabular_into_duckdb(&conn, "__manta_export", columns, rows)?;

    let tmp_path = std::env::temp_dir().join(format!(
        "manta-parquet-{}.parquet",
        uuid::Uuid::new_v4()
    ));
    let escaped = tmp_path.to_string_lossy().replace('\'', "''");
    let copy_res = conn.execute(
        &format!("COPY __manta_export TO '{escaped}' (FORMAT PARQUET)"),
        [],
    );
    let bytes = match copy_res {
        Ok(_) => std::fs::read(&tmp_path),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(std::io::Error::other(e));
        }
    };
    let _ = std::fs::remove_file(&tmp_path);
    bytes
}

fn infer_duckdb_parquet_type(col: &ColumnInfo, rows: &[Vec<Value>], idx: usize) -> &'static str {
    let mut saw_int = false;
    let mut saw_float = false;
    let mut saw_bool = false;
    let mut saw_bytes = false;
    let mut saw_text = false;
    // All rows: a later one that does not fit the type would end the export.
    for row in rows {
        match row.get(idx) {
            None | Some(Value::Null) => {}
            Some(Value::Int(_)) => saw_int = true,
            Some(Value::Float(_)) => saw_float = true,
            Some(Value::Bool(_)) => saw_bool = true,
            Some(Value::Bytes(_)) => saw_bytes = true,
            Some(Value::Text(_) | Value::Json(_)) => saw_text = true,
        }
    }
    if saw_text {
        return "VARCHAR";
    }
    if saw_bytes && !saw_int && !saw_float && !saw_bool {
        return "BLOB";
    }
    if saw_bool && !saw_int && !saw_float && !saw_bytes {
        return "BOOLEAN";
    }
    if saw_float && !saw_bool && !saw_bytes {
        return "DOUBLE";
    }
    if saw_int && !saw_bool && !saw_bytes {
        return "BIGINT";
    }
    let dt = col.data_type.to_ascii_lowercase();
    if dt.contains("bool") {
        "BOOLEAN"
    } else if dt.contains("int") || dt.contains("serial") {
        "BIGINT"
    } else if dt.contains("float") || dt.contains("double") || dt.contains("real") {
        "DOUBLE"
    } else if dt.contains("blob") || dt.contains("bytea") || dt.contains("binary") {
        "BLOB"
    } else {
        "VARCHAR"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_macro_ddl_table_macro() {
        assert_eq!(
            compose_macro_ddl("main", "t", &[], "SELECT 1", true),
            r#"CREATE MACRO "main"."t"() AS TABLE SELECT 1"#
        );
    }

    #[test]
    fn parquet_export_writes_valid_parquet_and_reads_back() {
        let cols = vec![
            ColumnInfo {
                name: "id".into(),
                data_type: "INTEGER".into(),
                ..Default::default()
            },
            ColumnInfo {
                name: "name".into(),
                data_type: "TEXT".into(),
                ..Default::default()
            },
            ColumnInfo {
                name: "score".into(),
                data_type: "DOUBLE".into(),
                ..Default::default()
            },
        ];
        let rows = vec![
            vec![Value::Int(1), Value::Text("Alice".into()), Value::Float(9.5)],
            vec![Value::Int(2), Value::Null, Value::Float(7.25)],
        ];
        let bytes = write_parquet_bytes(&cols, &rows).unwrap();
        assert!(bytes.starts_with(b"PAR1"));
        assert!(bytes.ends_with(b"PAR1"));

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("check.parquet");
        std::fs::write(&file, &bytes).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        let count: i64 = conn
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM read_parquet('{}')",
                    file.to_string_lossy().replace('\'', "''")
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn parquet_export_writes_text_after_many_rows_of_bytes() {
        let col = ColumnInfo { name: "value".into(), data_type: "json".into(), ..Default::default() };
        let mut rows = vec![vec![Value::Bytes(vec![0xff, 0x00])]; 300];
        rows.push(vec![Value::Text("tên \\ \n".into())]);
        let bytes = write_parquet_bytes(&[col], &rows).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mixed.parquet");
        std::fs::write(&file, &bytes).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        let sql = format!(
            "SELECT value, count(*) FROM read_parquet('{}') GROUP BY value ORDER BY 2",
            file.to_string_lossy()
        );
        let mut statement = conn.prepare(&sql).unwrap();
        let read = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let read: Vec<(String, i64)> = read.map(|row| row.unwrap()).collect();
        assert_eq!(read, [("tên \\ \n".into(), 1), (r"\xFF\x00".into(), 300)]);
    }

    #[test]
    fn query_tabular_with_duckdb_supports_group_by_and_rejects_writes() {
        let cols = vec![
            ColumnInfo {
                name: "region".into(),
                data_type: "TEXT".into(),
                ..Default::default()
            },
            ColumnInfo {
                name: "amount".into(),
                data_type: "INTEGER".into(),
                ..Default::default()
            },
        ];
        let rows = vec![
            vec![Value::Text("APAC".into()), Value::Int(100)],
            vec![Value::Text("EU".into()), Value::Int(50)],
            vec![Value::Text("APAC".into()), Value::Int(200)],
        ];
        let qr = query_tabular_with_duckdb(
            &cols,
            &rows,
            "SELECT region, COUNT(*) AS cnt, SUM(amount) AS total FROM data GROUP BY region ORDER BY total DESC",
            Some(100),
        )
        .unwrap();
        assert_eq!(qr.rows.len(), 2);
        assert_eq!(qr.rows[0][0], Value::Text("APAC".into()));
        assert_eq!(qr.rows[0][1], Value::Int(2));
        assert_eq!(qr.rows[0][2], Value::Int(300));

        let err = query_tabular_with_duckdb(&cols, &rows, "DROP TABLE data", Some(100))
            .unwrap_err();
        assert!(err.contains("read-only"), "{err}");
    }
}
