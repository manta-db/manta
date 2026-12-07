//! PostgreSQL driver: `deadpool_postgres` pools (one per database, created lazily),
//! optional SSH tunnel and rustls TLS.
//!
//! Read layer (layer 2 of the agent read defence): every read runs as
//! `BEGIN READ ONLY` -> statements -> `ROLLBACK` on one pooled connection. The user text is
//! first `prepare`d, which makes the server reject multi-statement strings, so it cannot
//! `COMMIT` its way out of the read-only transaction. A connection is returned to the pool
//! only after its `ROLLBACK` succeeded; otherwise (error, dropped future) it is discarded.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::{BufMut, BytesMut};
use deadpool_postgres::{ManagerConfig, Object, Pool, RecyclingMethod, Runtime};
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, ColumnOrigin, DataModel, DriverAdapter, DriverCapabilities, FailedRow,
    FailedStatement, ForeignKeyInfo, ImportBatchMsg, ImportedRow, IndexInfo, ObjectSchema,
    PG_CTID_COL, PageRequest, QueryResult, ReadBatch, ReadSource, ReferencingKey,
    RoutineDefinition, RoutineInfo, RoutineKind, RowErrorPolicy, RowImportOutcome, RowImportPlan,
    RowImportProgress, RowMutation, SchemaSummary, ScriptRunResult, ScriptStatementOutcome,
    SqlChunk, SqlImportOutcome, SqlImportProgress, SqlStreamMsg, Value, script_sql_preview,
};
use manta_core::{MantaError, Result};
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres::types::{Format, IsNull, ToSql, Type, to_sql_checked};
use tokio_postgres::{Client, NoTls, SimpleQueryMessage};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::cancel::{ExecGuard, Executions};
use crate::sql_util::{
    batch_row_cap, build_batch_insert_sql_in, build_delete_sql_in, build_edit_sql_in,
    build_insert_sql_in, build_page_sql_in, build_select_sql_in, delete_bind_values,
    edit_bind_values, quote_qualified, strip_hidden_row_id,
};
use crate::ssh::{ActiveTunnel, SshTunnelManager};
use crate::tls::build_rustls_config;

const ENGINE: EngineKind = EngineKind::Postgres;
const POOL_SIZE: usize = 8;
const CURSOR: &str = "manta_cur";

/// `now()` is the transaction's start and `statement_timestamp()` this statement's: they differ
/// only while an explicit transaction block is still open. Unlike a `SAVEPOINT` probe it never
/// errors on an idle session, so a successful write leaves nothing in the server log.
const OPEN_TRANSACTION_PROBE: &str = "SELECT now() <> statement_timestamp()";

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
        Some(Value::Bool(t == "t"))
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
}

impl Conn {
    fn client(&self) -> &Client {
        self.obj.as_ref().expect("connection present until drop")
    }

    /// After a read: ends the transaction and drops session-level advisory locks (they
    /// survive `ROLLBACK`). The connection goes back to the pool only if that succeeded and
    /// the statement was a plain row query; anything that ran through the simple-protocol
    /// fallback (EXPLAIN, `PREPARE`, ...) might have changed session state, so it is discarded.
    async fn reset_read(&mut self, plain: bool) -> Result<()> {
        let client = self.client();
        client.simple_query("ROLLBACK").await.map_err(pg_err)?;
        client
            .simple_query("SELECT pg_advisory_unlock_all()")
            .await
            .map_err(pg_err)?;
        self.dirty = !plain;
        Ok(())
    }

    /// Ends any open transaction; on success the connection may go back to the pool.
    async fn rollback(&mut self) -> Result<()> {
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
        let host = cfg.host.clone().unwrap_or_else(|| "localhost".into());
        let port = cfg.port.unwrap_or(5432);
        let mut base = tokio_postgres::Config::new();
        base.user(cfg.username.as_deref().unwrap_or("postgres"));
        if let Some(pw) = &secrets.password {
            base.password(pw);
        }
        base.connect_timeout(Duration::from_secs(15));
        base.application_name("manta");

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
        let driver = Self {
            base,
            tls,
            default_db: cfg
                .default_database
                .clone()
                .unwrap_or_else(|| "postgres".into()),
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
            recycling_method: RecyclingMethod::Clean,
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
        })
    }

    /// Fetches the backend pid (optionally after `prefix`, in the same round trip) and
    /// registers this execution; dropping the guard before `finish` cancels it server-side.
    async fn track(&self, conn: &Conn, prefix: Option<&str>) -> Result<ExecGuard> {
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
        Ok(ExecGuard::begin(&self.execs, pid, move |reg, key, seq| {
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
        }))
    }

    /// Runs `queries` (each with an optional row limit) inside one read-only transaction.
    async fn read_only(
        &self,
        database: &str,
        queries: &[(String, Option<usize>)],
        with_origin: bool,
    ) -> Result<Vec<QueryResult>> {
        let mut conn = self.acquire(database).await?;
        conn.dirty = true;
        let mut exec = self.track(&conn, Some("BEGIN READ ONLY")).await?;
        let mut out = Vec::new();
        let mut failure = None;
        let mut plain = true;
        for (sql, limit) in queries {
            match run_query(conn.client(), sql, *limit, with_origin, &mut plain).await {
                Ok(r) => out.push(r),
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        exec.finish();
        let rolled_back = conn.reset_read(plain).await;
        if let Some(e) = failure {
            return Err(e);
        }
        rolled_back?;
        Ok(out)
    }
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
    sql: &str,
    limit: Option<usize>,
    with_origin: bool,
    plain: &mut bool,
) -> Result<QueryResult> {
    let start = Instant::now();
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let stmt = client.prepare(sql).await.map_err(pg_err)?;
    let (types, mut columns) = describe(&stmt);
    if with_origin {
        attach_origins(client, &stmt, &mut columns).await?;
    }
    let mut msgs = None;
    if !types.is_empty() && declare_cursor(client, sql).await? {
        let fetch = match limit {
            Some(l) => format!("FETCH FORWARD {} FROM {CURSOR}", l.saturating_add(1)),
            None => format!("FETCH ALL FROM {CURSOR}"),
        };
        let fetched = client.simple_query(&fetch).await.map_err(pg_err)?;
        close_cursor(client).await?;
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

/// Declares the read cursor inside a savepoint. `false` means the server refused a cursor
/// for this statement (EXPLAIN, SHOW, ...); the savepoint is rolled back so the
/// transaction stays usable.
async fn declare_cursor(client: &Client, sql: &str) -> Result<bool> {
    client
        .simple_query("SAVEPOINT manta_decl")
        .await
        .map_err(pg_err)?;
    match client
        .execute(&format!("DECLARE {CURSOR} NO SCROLL CURSOR FOR {sql}"), &[])
        .await
    {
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

/// Closes the cursor from `declare_cursor` and releases its savepoint.
async fn close_cursor(client: &Client) -> Result<()> {
    client
        .simple_query(&format!("CLOSE {CURSOR}; RELEASE SAVEPOINT manta_decl"))
        .await
        .map_err(pg_err)?;
    Ok(())
}

/// Resolves base-table origins for `stmt`'s columns via one catalog lookup.
async fn attach_origins(
    client: &Client,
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
    let rows = client
        .query(
            "SELECT c.oid::int8, n.nspname::text, c.relname::text, a.attnum, a.attname::text \
             FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 \
             WHERE c.oid::int8 = ANY($1)",
            &[&oids],
        )
        .await
        .map_err(pg_err)?;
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
    sql: &str,
    batch: usize,
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
    plain: &mut bool,
) -> Result<u64> {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let stmt = client.prepare(sql).await.map_err(pg_err)?;
    let (types, columns) = describe(&stmt);
    if tx.send(ReadBatch::Columns(columns)).await.is_err() {
        return Ok(0);
    }
    let mut sent = 0u64;
    let mut declared = false;
    if !types.is_empty() {
        declared = declare_cursor(client, sql).await?;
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
        close_cursor(client).await?;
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
        quote_qualified(ENGINE, Some(schema), name),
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
    rels: Vec<(i64, String, String, String)>,
) -> Result<Vec<ObjectSchema>> {
    let oids: Vec<i64> = rels.iter().map(|r| r.0).collect();
    let params: &[&(dyn ToSql + Sync)] = &[&oids];
    let (columns, indexes, foreign_keys) = tokio::try_join!(
        client.query(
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
             ORDER BY a.attrelid, a.attnum",
            params,
        ),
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

#[async_trait]
impl DriverAdapter for PostgresDriver {
    fn engine(&self) -> EngineKind {
        ENGINE
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::Tabular,
            supports_schemas: true,
            supports_transactions: true,
            supports_explain: true,
            supports_cancel: true,
            supports_inline_edit: true,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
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

    /// `object` is a table name, or `schema.table` to disambiguate.
    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let conn = self.acquire(database).await?;
        let client = conn.client();
        let found = client
            .query(
                "SELECT c.oid::int8, n.nspname::text, c.relname::text, c.relkind::text \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind IN ('r','p','v','m','f') \
                   AND n.nspname NOT IN ('pg_catalog','information_schema') \
                   AND n.nspname NOT LIKE 'pg\\_toast%' \
                   AND ($1::text IS NULL OR c.relname = $1 OR n.nspname || '.' || c.relname = $1) \
                 ORDER BY n.nspname, c.relname",
                &[&object],
            )
            .await
            .map_err(pg_err)?;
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
        let objects = objects_schema(client, rels).await?;
        let database = if database.is_empty() {
            self.default_db.clone()
        } else {
            database.to_string()
        };
        Ok(SchemaSummary { database, objects })
    }

    async fn list_routines(&self, database: &str) -> Result<Vec<RoutineInfo>> {
        let conn = self.acquire(database).await?;
        let client = conn.client();
        let mut out = Vec::new();
        let rows = client
            .query(
                "SELECT p.prokind::text, n.nspname::text, p.proname::text, \
                        pg_get_function_identity_arguments(p.oid) \
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE p.prokind IN ('f','p') \
                   AND n.nspname NOT IN ('pg_catalog','information_schema') \
                   AND n.nspname NOT LIKE 'pg\\_toast%' \
                   AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = p.oid \
                                   AND d.classid = 'pg_proc'::regclass AND d.deptype = 'e')",
                &[],
            )
            .await
            .map_err(pg_err)?;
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
        let rows = client
            .query(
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
                &[],
            )
            .await
            .map_err(pg_err)?;
        for r in &rows {
            out.push(RoutineInfo {
                kind: RoutineKind::Trigger,
                schema: Some(r.get(0)),
                name: r.get(1),
                signature: None,
                table: Some(r.get(2)),
            });
        }
        let rows = client
            .query(
                "SELECT n.nspname::text, c.relname::text \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE c.relkind = 'S' \
                   AND n.nspname NOT IN ('pg_catalog','information_schema') \
                   AND n.nspname NOT LIKE 'pg\\_toast%' \
                   AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = c.oid \
                                   AND d.classid = 'pg_class'::regclass AND d.deptype = 'e')",
                &[],
            )
            .await
            .map_err(pg_err)?;
        for r in &rows {
            out.push(RoutineInfo {
                kind: RoutineKind::Sequence,
                schema: Some(r.get(0)),
                name: r.get(1),
                signature: None,
                table: None,
            });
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
        let qualified = quote_qualified(EngineKind::Postgres, Some(schema), name);
        Ok(Some(format!("CREATE OR REPLACE VIEW {qualified} AS\n{body}")))
    }

    async fn routine_definition(
        &self,
        database: &str,
        routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        let conn = self.acquire(database).await?;
        let client = conn.client();
        let schema = routine.schema.as_deref().unwrap_or_default();
        let prop = |k: &str, v: String| (k.to_string(), v);
        match routine.kind {
            RoutineKind::Function | RoutineKind::Procedure => {
                let sig = routine.signature.as_deref().unwrap_or_default();
                let Some(r) = client
                    .query_opt(
                        "SELECT pg_get_functiondef(p.oid), l.lanname::text, p.provolatile::text, \
                                pg_get_function_result(p.oid), pg_get_userbyid(p.proowner)::text, \
                                p.prokind::text \
                         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                         JOIN pg_language l ON l.oid = p.prolang \
                         WHERE n.nspname = $1 AND p.proname = $2 AND p.prokind IN ('f','p') \
                           AND pg_get_function_identity_arguments(p.oid) = $3",
                        &[&schema, &routine.name, &sig],
                    )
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
                    ddl: Some(r.get(0)),
                    properties,
                }))
            }
            RoutineKind::Trigger => {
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
            RoutineKind::Sequence => {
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
            _ => Ok(None),
        }
    }

    async fn referencing_keys(&self, database: &str, object: &str) -> Result<Vec<ReferencingKey>> {
        let (schema, table) = split_object(object);
        let qualified = quote_qualified(ENGINE, schema, table);
        let conn = self.acquire(database).await?;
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

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let (schema, table) = split_object(&req.object);
        let table = table.to_string();
        let schema = schema.map(str::to_string);
        let req = PageRequest {
            object: table,
            ..req
        };
        // The raw `filter` is embedded in the SQL: only ever run it read-only.
        let (sql, count_sql) = build_page_sql_in(ENGINE, schema.as_deref(), &req);
        let mut results = match self
            .read_only(database, &[(sql, None), (count_sql.clone(), None)], false)
            .await
        {
            Ok(mut res) => {
                if req.include_row_id
                    && let Some(page) = res.first_mut()
                {
                    strip_hidden_row_id(page, PG_CTID_COL);
                }
                res
            }
            Err(_) if req.include_row_id => {
                let fallback = PageRequest {
                    include_row_id: false,
                    ..req
                };
                let (fallback_sql, _) = build_page_sql_in(ENGINE, schema.as_deref(), &fallback);
                self.read_only(database, &[(fallback_sql, None), (count_sql, None)], false)
                    .await?
            }
            Err(e) => return Err(e),
        };
        let count = results.pop().expect("two results");
        let mut page = results.pop().expect("two results");
        page.total_count = match count.rows.first().and_then(|r| r.first()) {
            Some(Value::Int(n)) => Some(*n as u64),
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
                let (schema, table) = split_object(&object);
                build_select_sql_in(ENGINE, schema, table, filter.as_deref(), &sort)
            }
        };
        let mut conn = self.acquire(database).await?;
        conn.dirty = true;
        let mut exec = self.track(&conn, Some("BEGIN READ ONLY")).await?;
        let mut plain = true;
        let result = run_stream(conn.client(), &sql, batch, &tx, &mut plain).await;
        exec.finish();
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
        let mut r = self
            .read_only(database, &[(query.to_string(), limit)], true)
            .await?;
        Ok(r.pop().expect("one result"))
    }

    /// `rows_affected` is the sum of the command counts of every statement in the batch
    /// (a `SELECT` in the batch contributes the number of rows it returned).
    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let mut conn = self.acquire(database).await?;
        conn.dirty = true;
        let mut exec = self.track(&conn, None).await?;
        let start = Instant::now();
        let batch = conn.client().simple_query(statement).await;
        exec.finish();
        let msgs = match batch {
            Ok(m) => m,
            Err(e) => {
                // Success makes the connection clean again; failure keeps it discarded.
                let _ = conn.rollback().await;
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
        let probe = conn
            .client()
            .simple_query(OPEN_TRANSACTION_PROBE)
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
                    && let Some(limit) = row_limit
                    && starts_with_query_keyword(sql)
                    && declare_cursor(client, sql).await.unwrap_or(false)
                {
                    let fetch = format!("FETCH FORWARD {} FROM {CURSOR}", limit.saturating_add(1));
                    let fetched = client.simple_query(&fetch).await;
                    let closed = close_cursor(client).await;
                    match (fetched, closed) {
                        (Ok(m), Ok(())) => m,
                        (Err(e), _) => {
                            let _ = client.batch_execute("ROLLBACK").await;
                            return Err(MantaError::Driver(format!(
                                "Statement #{stmt_num} failed: {}",
                                pg_err(e)
                            )));
                        }
                        (_, Err(e)) => {
                            let _ = client.batch_execute("ROLLBACK").await;
                            return Err(MantaError::Driver(format!(
                                "Statement #{stmt_num} failed: {e}"
                            )));
                        }
                    }
                } else {
                    match client.simple_query(sql).await {
                        Ok(m) => m,
                        Err(e) => {
                            let _ = client.batch_execute("ROLLBACK").await;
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
            } else {
                let probe = client
                    .simple_query(OPEN_TRANSACTION_PROBE)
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

        exec.finish();
        out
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
                        build_insert_sql_in(ENGINE, schema, table, insert),
                        insert.values.iter().map(|(_, v)| PgText(v)).collect(),
                    )),
                    RowMutation::Update(edit) => build_edit_sql_in(ENGINE, schema, table, edit)
                        .map(|sql| {
                            let params = edit_bind_values(edit).into_iter().map(PgText).collect();
                            (sql, params)
                        }),
                    RowMutation::Delete(delete) => {
                        build_delete_sql_in(ENGINE, schema, table, delete).map(|sql| {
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
        exec.finish();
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
        if plan.columns.is_empty() {
            return Err(MantaError::QueryRejected(
                "import requires at least one column".into(),
            ));
        }
        let (schema, table) = split_object(&plan.target_table);
        let cap = batch_row_cap(ENGINE, plan.columns.len(), 500);
        let single_sql = build_batch_insert_sql_in(ENGINE, schema, table, &plan.columns, 1)?;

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

            let single_stmt = match client.prepare(&single_sql).await {
                Ok(s) => s,
                Err(e) => {
                    if plan.single_transaction {
                        let _ = client.batch_execute("ROLLBACK").await;
                    }
                    return Err(pg_err(e));
                }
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
                            let use_sp = plan.single_transaction;
                            if use_sp {
                                client
                                    .batch_execute("SAVEPOINT manta_imp_batch")
                                    .await
                                    .map_err(pg_err)?;
                            }
                            let batch_res = pg_exec_batch(
                                client,
                                schema,
                                table,
                                &plan.columns,
                                slice,
                                &mut cached_batch,
                            )
                            .await;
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
                                            if client
                                                .batch_execute("SAVEPOINT manta_imp_probe")
                                                .await
                                                .is_ok()
                                            {
                                                for row in slice {
                                                    if let Err(e) =
                                                        pg_exec_one(client, &single_stmt, row).await
                                                    {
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
                                                match pg_exec_one(client, &single_stmt, row).await {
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
                                                match pg_exec_one(client, &single_stmt, row).await {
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

        exec.finish();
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
                        let _ = client.batch_execute("ROLLBACK").await;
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
                                    let _ = client.batch_execute("ROLLBACK").await;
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
                                        let _ = client.batch_execute("ROLLBACK").await;
                                        return Err(MantaError::Cancelled);
                                    }
                                } else {
                                    let _ = client.batch_execute("ROLLBACK").await;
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

        exec.finish();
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

async fn pg_exec_batch(
    client: &Client,
    schema: Option<&str>,
    table: &str,
    columns: &[String],
    rows: &[ImportedRow],
    cached: &mut Option<(usize, tokio_postgres::Statement)>,
) -> Result<()> {
    let stmt = match cached {
        Some((n, s)) if *n == rows.len() => s,
        _ => {
            let sql = build_batch_insert_sql_in(ENGINE, schema, table, columns, rows.len())?;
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
        assert!(OPEN_TRANSACTION_PROBE.starts_with("SELECT "));
        assert!(
            !OPEN_TRANSACTION_PROBE
                .to_ascii_uppercase()
                .contains("SAVEPOINT")
        );
    }

    #[test]
    fn probe_result_is_parsed_strictly() {
        assert!(probe_says_open(Some("t")).unwrap());
        assert!(!probe_says_open(Some("f")).unwrap());
        assert!(probe_says_open(None).is_err());
        assert!(probe_says_open(Some("true")).is_err());
    }
}
