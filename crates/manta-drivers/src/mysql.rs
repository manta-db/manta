//! MySQL / MariaDB driver on a `mysql_async` pool (`reset_connection(true)`), with optional
//! SSH tunnel and rustls TLS (ring provider; see [`build_ssl_opts`]).
//!
//! Read layer (layer 2): every read runs as `START TRANSACTION READ ONLY` -> statement ->
//! `ROLLBACK`. The statement is *prepared*, never sent as text: the server rejects
//! multi-statement text in `PREPARE`, so user SQL cannot `COMMIT` out of the transaction.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, ColumnOrigin, DataModel, DriverAdapter, DriverCapabilities, FailedRow,
    FailedStatement, ForeignKeyInfo, ImportBatchMsg, IndexInfo, ObjectSchema, PageRequest,
    QueryResult, ReadBatch, ReadSource, ReferencingKey, RoutineDefinition, RoutineInfo,
    RoutineKind, RowErrorPolicy, RowImportOutcome, RowImportPlan, RowImportProgress, RowMutation,
    SchemaSummary, ScriptRunResult, ScriptStatementOutcome, SqlChunk, SqlImportOutcome,
    SqlImportProgress, SqlStreamMsg, Value, script_sql_preview,
};
use manta_core::{MantaError, Result};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::{Protocol, Queryable};
use mysql_async::{
    ClientIdentity, Column, Conn, Opts, OptsBuilder, Params, Pool, PoolConstraints, PoolOpts, Row,
    SslOpts, TxOpts, Value as MyValue,
};

use crate::cancel::{ExecGuard, Executions};
use crate::sql_util::{
    batch_row_cap, build_batch_insert_sql_in, build_delete_sql_in, build_edit_sql_in,
    build_insert_sql_in, build_page_sql_in, build_select_sql_in, delete_bind_values,
    edit_bind_values, quote_ident, quote_qualified,
};
use crate::ssh::{ActiveTunnel, SshTunnelManager};

/// MySQL error `ER_CANT_CHANGE_TX_CHARACTERISTICS` (same code on MariaDB).
const ER_CANT_CHANGE_TX_CHARACTERISTICS: u16 = 1568;
const ER_ACCESS_DENIED: u16 = 1045;
const BINARY_CHARSET: u16 = 63;
const POOL_SIZE: usize = 8;

fn my_err(e: mysql_async::Error) -> MantaError {
    match e {
        mysql_async::Error::Server(s) => {
            let msg = format!("{} ({}): {}", s.code, s.state, s.message);
            if s.code == ER_ACCESS_DENIED {
                MantaError::Auth(msg)
            } else {
                MantaError::Driver(msg)
            }
        }
        mysql_async::Error::Io(e) => MantaError::Connection(e.to_string()),
        other => MantaError::Driver(other.to_string()),
    }
}

fn server_code(e: &mysql_async::Error) -> Option<u16> {
    match e {
        mysql_async::Error::Server(s) => Some(s.code),
        _ => None,
    }
}

fn to_my(v: &Value) -> MyValue {
    match v {
        Value::Null => MyValue::NULL,
        Value::Bool(b) => MyValue::Int(i64::from(*b)),
        Value::Int(i) => MyValue::Int(*i),
        Value::Float(f) => MyValue::Double(*f),
        Value::Text(s) => MyValue::Bytes(s.clone().into_bytes()),
        Value::Bytes(b) => MyValue::Bytes(b.clone()),
        Value::Json(j) => MyValue::Bytes(j.to_string().into_bytes()),
    }
}

fn fmt_micros(us: u32) -> String {
    if us == 0 {
        String::new()
    } else {
        format!(".{us:06}")
    }
}

fn from_my(v: &MyValue, col: &Column) -> Value {
    let ty = col.column_type();
    match v {
        MyValue::NULL => Value::Null,
        MyValue::Int(i) => Value::Int(*i),
        MyValue::UInt(u) => i64::try_from(*u)
            .map(Value::Int)
            .unwrap_or_else(|_| Value::Text(u.to_string())),
        MyValue::Float(f) => Value::Float(f.to_string().parse().unwrap_or(f64::from(*f))),
        MyValue::Double(f) => Value::Float(*f),
        MyValue::Date(y, mo, d, h, mi, s, us) => {
            if ty == ColumnType::MYSQL_TYPE_DATE {
                Value::Text(format!("{y:04}-{mo:02}-{d:02}"))
            } else {
                Value::Text(format!(
                    "{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}{}",
                    fmt_micros(*us)
                ))
            }
        }
        MyValue::Time(neg, days, h, mi, s, us) => {
            let hours = u32::from(*h) + days * 24;
            Value::Text(format!(
                "{}{hours:02}:{mi:02}:{s:02}{}",
                if *neg { "-" } else { "" },
                fmt_micros(*us)
            ))
        }
        MyValue::Bytes(b) => {
            let binary = matches!(
                ty,
                ColumnType::MYSQL_TYPE_TINY_BLOB
                    | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
                    | ColumnType::MYSQL_TYPE_LONG_BLOB
                    | ColumnType::MYSQL_TYPE_BLOB
                    | ColumnType::MYSQL_TYPE_STRING
                    | ColumnType::MYSQL_TYPE_VAR_STRING
                    | ColumnType::MYSQL_TYPE_VARCHAR
            ) && (col.character_set() == BINARY_CHARSET
                || col.flags().contains(ColumnFlags::BINARY_FLAG)
                    && col.character_set() == BINARY_CHARSET)
                || matches!(
                    ty,
                    ColumnType::MYSQL_TYPE_GEOMETRY | ColumnType::MYSQL_TYPE_BIT
                );
            if binary {
                Value::Bytes(b.clone())
            } else if ty == ColumnType::MYSQL_TYPE_JSON {
                serde_json::from_slice(b)
                    .map(Value::Json)
                    .unwrap_or_else(|_| Value::Text(String::from_utf8_lossy(b).into_owned()))
            } else {
                Value::Text(String::from_utf8_lossy(b).into_owned())
            }
        }
    }
}

fn column_info(col: &Column) -> ColumnInfo {
    let org_table = col.org_table_str();
    let origin = (!org_table.is_empty()).then(|| ColumnOrigin {
        database: Some(col.schema_str().into_owned()),
        table: org_table.into_owned(),
        column: col.org_name_str().into_owned(),
    });
    ColumnInfo {
        name: col.name_str().into_owned(),
        data_type: format!("{:?}", col.column_type())
            .trim_start_matches("MYSQL_TYPE_")
            .to_ascii_lowercase(),
        nullable: !col.flags().contains(ColumnFlags::NOT_NULL_FLAG),
        is_primary_key: col.flags().contains(ColumnFlags::PRI_KEY_FLAG),
        default_value: None,
        is_auto_generated: col.flags().contains(ColumnFlags::AUTO_INCREMENT_FLAG),
        origin,
        is_generated: false,
        on_update_expr: None,
        enum_values: Vec::new(),
    }
}

pub struct MySqlDriver {
    engine: EngineKind,
    pool: Pool,
    opts: Opts,
    default_db: Option<String>,
    execs: Arc<Executions>,
    tunnel: Mutex<Option<ActiveTunnel>>,
}

/// Builds mysql_async's TLS options with the same trust policy as
/// [`crate::tls::build_rustls_config`]: system roots plus `ca_cert_path`, nothing bundled
/// (mysql_async cannot take a `rustls::ClientConfig`, so it is configured through `SslOpts`).
///
/// `tunnel_host` is the real server name when connecting through a local SSH tunnel.
pub fn build_ssl_opts(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    tunnel_host: Option<&str>,
) -> Result<SslOpts> {
    let tls = &cfg.tls;
    let mut roots = Vec::new();
    // Individual unusable system certs are ignored; the rest remain valid.
    let mut probe = rustls::RootCertStore::empty();
    for c in rustls_native_certs::load_native_certs().certs {
        if probe.add(c.clone()).is_ok() {
            roots.push(c.as_ref().to_vec().into());
        }
    }
    if let Some(ca) = &tls.ca_cert_path {
        let pem = std::fs::read(ca).map_err(|e| {
            MantaError::Connection(format!("cannot read certificate {}: {e}", ca.display()))
        })?;
        let usable = rustls_pemfile::certs(&mut pem.as_slice())
            .filter_map(|c| c.ok())
            .any(|c| probe.add(c).is_ok());
        if !usable {
            return Err(MantaError::Connection(format!(
                "no usable CA certificate in {}",
                ca.display()
            )));
        }
        roots.push(pem.into());
    }
    let mut ssl = SslOpts::default()
        .with_disable_built_in_roots(true)
        .with_root_certs(roots);
    match (&tls.client_cert_path, secrets.tls_client_key_pem.as_deref()) {
        (Some(cert), Some(key)) => {
            ssl = ssl.with_client_identity(Some(ClientIdentity::new(
                cert.clone().into(),
                key.as_bytes().to_vec().into(),
            )));
        }
        (Some(p), None) => {
            return Err(MantaError::Auth(format!(
                "TLS client certificate {} configured but no client key is stored",
                p.display()
            )));
        }
        (None, Some(_)) => {
            return Err(MantaError::Auth(
                "TLS client key is stored but no client certificate path is configured".into(),
            ));
        }
        (None, None) => {}
    }
    if tls.danger_accept_invalid_certs {
        ssl = ssl
            .with_danger_accept_invalid_certs(true)
            .with_danger_skip_domain_validation(true);
    }
    // Through a tunnel the TCP peer is 127.0.0.1: verify the certificate against the real host.
    if let Some(h) = tunnel_host {
        ssl = ssl.with_danger_tls_hostname_override(Some(h.to_string()));
    }
    Ok(ssl)
}

impl MySqlDriver {
    /// Opens the SSH tunnel (when configured), builds the pool and verifies it with a checkout.
    /// `cfg.engine` (MySql or MariaDb) is reported by [`DriverAdapter::engine`].
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let host = cfg.host.clone().unwrap_or_else(|| "localhost".into());
        let port = cfg.port.unwrap_or(3306);
        let (tunnel, connect_host, connect_port) =
            match ssh.open_for_connection(cfg, secrets, &host, port).await? {
                Some(t) => {
                    let p = t.local_port();
                    (Some(t), "127.0.0.1".to_string(), p)
                }
                None => (None, host.clone(), port),
            };
        let mut builder = OptsBuilder::default()
            .ip_or_hostname(connect_host)
            .tcp_port(connect_port)
            .user(Some(cfg.username.as_deref().unwrap_or("root")))
            .pass(secrets.password.clone())
            .db_name(cfg.default_database.clone())
            .prefer_socket(false)
            .client_found_rows(true)
            .stmt_cache_size(0)
            .pool_opts(
                PoolOpts::default()
                    .with_constraints(PoolConstraints::new(0, POOL_SIZE).expect("0 <= max"))
                    .with_reset_connection(true),
            );
        if cfg.tls.enabled {
            let tunnel_host = tunnel.is_some().then_some(host.as_str());
            builder = builder.ssl_opts(build_ssl_opts(cfg, secrets, tunnel_host)?);
        }
        let opts = Opts::from(builder);
        let driver = Self {
            engine: cfg.engine,
            pool: Pool::new(opts.clone()),
            opts,
            default_db: cfg.default_database.clone(),
            execs: Arc::default(),
            tunnel: Mutex::new(tunnel),
        };
        let mut conn = tokio::time::timeout(Duration::from_secs(15), driver.pool.get_conn())
            .await
            .map_err(|_| MantaError::Connection(format!("connect to {host}:{port} timed out")))?
            .map_err(|e| match my_err(e) {
                MantaError::Driver(m) => MantaError::Connection(m),
                other => other,
            })?;
        conn.query_drop("SELECT 1").await.map_err(my_err)?;
        drop(conn);
        Ok(driver)
    }

    /// Number of server-side cancels launched by dropped futures (test hook).
    #[doc(hidden)]
    pub fn cancels_fired(&self) -> u64 {
        self.execs.cancels_fired()
    }

    fn effective_db<'a>(&'a self, database: &'a str) -> Option<&'a str> {
        if database.is_empty() {
            self.default_db.as_deref()
        } else {
            Some(database)
        }
    }

    /// Checks out a connection, selects the database and registers the execution: dropping
    /// the guard before `finish` kills exactly this execution's query (`KILL QUERY` on a
    /// separate connection, opened first and sent only if the execution is still current).
    async fn acquire(&self, database: &str) -> Result<(Conn, ExecGuard)> {
        let mut conn = self.pool.get_conn().await.map_err(|e| match my_err(e) {
            MantaError::Driver(m) => MantaError::Connection(m),
            other => other,
        })?;
        if let Some(db) = self.effective_db(database) {
            conn.query_drop(format!("USE {}", quote_ident(self.engine, db)))
                .await
                .map_err(my_err)?;
        }
        let id = conn.id().to_string();
        let opts = self.opts.clone();
        let guard = ExecGuard::begin(&self.execs, id, move |reg, key, seq| {
            Box::pin(async move {
                if let Ok(mut killer) = Conn::new(opts).await {
                    if reg.is_current(&key, seq) {
                        let _ = killer.query_drop(format!("KILL QUERY {key}")).await;
                    }
                    let _ = killer.disconnect().await;
                }
                reg.end(&key, seq);
            })
        });
        Ok((conn, guard))
    }

    /// Runs `queries` (each with an optional row limit) inside one read-only transaction.
    async fn read_only(
        &self,
        database: &str,
        queries: &[(String, Option<usize>)],
    ) -> Result<Vec<QueryResult>> {
        let (mut conn, mut exec) = self.acquire(database).await?;
        // The guard is disarmed however the body ends: only a dropped future may cancel.
        let body: Result<Vec<QueryResult>> = async {
            enter_read_only(&mut conn).await?;
            let mut out = Vec::new();
            for (sql, limit) in queries {
                out.push(run_prepared(&mut conn, &self.opts, sql, *limit).await?);
            }
            Ok(out)
        }
        .await;
        exec.finish();
        let (out, failure) = match body {
            Ok(out) => (out, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let restored = leave_read_only(conn).await;
        if let Err(e) = restored
            && failure.is_none()
        {
            return Err(my_err(e));
        }
        match failure {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }
}

/// Makes the session read-only and opens a read-only transaction. Session-level read-only is
/// what makes MySQL refuse DDL too: DDL implicitly commits and would otherwise run outside the
/// READ ONLY transaction.
async fn enter_read_only(conn: &mut Conn) -> Result<()> {
    conn.query_drop("SET SESSION TRANSACTION READ ONLY")
        .await
        .map_err(my_err)?;
    conn.query_drop("START TRANSACTION READ ONLY")
        .await
        .map_err(my_err)
}

/// Undoes `enter_read_only`. On failure the connection is disconnected: never hand one with
/// unknown tx/session state back to the pool.
async fn leave_read_only(mut conn: Conn) -> std::result::Result<(), mysql_async::Error> {
    let restored = match conn.query_drop("ROLLBACK").await {
        Ok(()) => conn.query_drop("SET SESSION TRANSACTION READ WRITE").await,
        Err(e) => Err(e),
    };
    if restored.is_err() {
        let _ = conn.disconnect().await;
    }
    restored
}

/// Stops a result set early: kills the running statement from a second connection instead of
/// draining the unread rows, then reads whatever was already in flight (which ends with an
/// "interrupted" error, ignored).
async fn kill_and_drain<P: Protocol>(
    opts: &Opts,
    conn_id: u32,
    result: mysql_async::QueryResult<'_, '_, P>,
) {
    if let Ok(mut killer) = Conn::new(opts.clone()).await {
        let _ = killer.query_drop(format!("KILL QUERY {conn_id}")).await;
        let _ = killer.disconnect().await;
    }
    let _ = result.drop_result().await;
}

/// Streams one statement on a connection already inside a read-only transaction: the columns
/// first, then the rows in chunks of `batch`. Returns the rows sent; a vanished receiver ends
/// the stream early (the server-side query is killed) with `Ok`.
async fn run_stream(
    conn: &mut Conn,
    opts: &Opts,
    sql: &str,
    batch: usize,
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
) -> Result<u64> {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let stmt = conn.prep(sql).await.map_err(my_err)?;
    let conn_id = conn.id();
    let run = async {
        let mut result = conn.exec_iter(&stmt, ()).await.map_err(my_err)?;
        let columns: Vec<ColumnInfo> = result
            .columns()
            .as_deref()
            .map(|c| c.iter().map(column_info).collect())
            .unwrap_or_default();
        let mut sent = 0u64;
        let mut rows = Vec::with_capacity(batch);
        let mut receiver_gone = tx.send(ReadBatch::Columns(columns)).await.is_err();
        while !receiver_gone {
            let Some(row) = result.next().await.map_err(my_err)? else {
                break;
            };
            rows.push(convert_row(&row));
            if rows.len() == batch {
                let n = rows.len() as u64;
                let full = std::mem::replace(&mut rows, Vec::with_capacity(batch));
                receiver_gone = tx.send(ReadBatch::Rows(full)).await.is_err();
                if !receiver_gone {
                    sent += n;
                }
            }
        }
        if !receiver_gone && !rows.is_empty() {
            let n = rows.len() as u64;
            receiver_gone = tx.send(ReadBatch::Rows(rows)).await.is_err();
            if !receiver_gone {
                sent += n;
            }
        }
        if receiver_gone {
            kill_and_drain(opts, conn_id, result).await;
        } else {
            result.drop_result().await.map_err(my_err)?;
        }
        Ok::<_, MantaError>(sent)
    };
    let out = run.await;
    let closed = conn.close(stmt).await;
    let sent = out?;
    closed.map_err(my_err)?;
    Ok(sent)
}

/// Prepares and runs one statement. When `limit` cuts the result short, the server-side query
/// is killed (from a second connection) instead of draining the unread rows.
async fn run_prepared(
    conn: &mut Conn,
    opts: &Opts,
    sql: &str,
    limit: Option<usize>,
) -> Result<QueryResult> {
    let start = Instant::now();
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let stmt = conn.prep(sql).await.map_err(my_err)?;
    let conn_id = conn.id();
    let run = async {
        let mut result = conn.exec_iter(&stmt, ()).await.map_err(my_err)?;
        let cols = result.columns();
        let columns: Vec<ColumnInfo> = cols
            .as_deref()
            .map(|c| c.iter().map(column_info).collect())
            .unwrap_or_default();
        let mut rows = Vec::new();
        let mut truncated = false;
        while let Some(row) = result.next().await.map_err(my_err)? {
            if limit.is_some_and(|l| rows.len() >= l) {
                truncated = true;
                break;
            }
            rows.push(convert_row(&row));
        }
        if truncated {
            kill_and_drain(opts, conn_id, result).await;
        } else {
            result.drop_result().await.map_err(my_err)?;
        }
        Ok::<_, MantaError>((columns, rows, truncated))
    };
    let out = run.await;
    let (columns, rows, truncated) = match out {
        Ok(v) => v,
        Err(e) => {
            let _ = conn.close(stmt).await;
            return Err(e);
        }
    };
    conn.close(stmt).await.map_err(my_err)?;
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

fn convert_row(row: &Row) -> Vec<Value> {
    row.columns_ref()
        .iter()
        .enumerate()
        .map(|(i, col)| row.as_ref(i).map_or(Value::Null, |v| from_my(v, col)))
        .collect()
}

fn text(row: &Row, i: usize) -> String {
    row.get::<Option<String>, _>(i)
        .flatten()
        .unwrap_or_default()
}

/// Picks the DDL column by name; NULL or missing column → None.
fn show_create_ddl(columns: &[String], row: &[Option<String>], wanted: &str) -> Option<String> {
    let i = columns.iter().position(|c| c == wanted)?;
    row.get(i).cloned().flatten()
}

fn is_current_timestamp_keyword(s: &str) -> bool {
    let t = s.trim();
    if t.eq_ignore_ascii_case("CURRENT_TIMESTAMP") {
        return true;
    }
    let prefix_len = "current_timestamp(".len();
    if !t
        .get(..prefix_len)
        .is_some_and(|p| p.eq_ignore_ascii_case("current_timestamp("))
    {
        return false;
    }
    let Some(inner) = t[prefix_len..].strip_suffix(')') else {
        return false;
    };
    inner.is_empty() || inner.chars().all(|c| c.is_ascii_digit())
}

fn is_mysql_numeric_type(data_type: &str) -> bool {
    let base = data_type
        .split('(')
        .next()
        .unwrap_or(data_type)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "tinyint"
            | "smallint"
            | "mediumint"
            | "int"
            | "integer"
            | "bigint"
            | "decimal"
            | "dec"
            | "numeric"
            | "fixed"
            | "float"
            | "double"
            | "real"
            | "bool"
            | "boolean"
            | "year"
            | "bit"
    )
}

/// Normalizes `information_schema.COLUMNS.COLUMN_DEFAULT` into a valid SQL default expression.
pub(crate) fn normalize_mysql_default(
    engine: EngineKind,
    raw: Option<&str>,
    data_type: &str,
    extra: &str,
) -> Option<String> {
    let raw = raw?;
    if engine == EngineKind::MariaDb {
        return if raw.eq_ignore_ascii_case("NULL") {
            None
        } else {
            Some(raw.to_string())
        };
    }

    let has_default_generated = extra
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .any(|w| w.eq_ignore_ascii_case("DEFAULT_GENERATED"));
    if has_default_generated {
        let trimmed = raw.trim();
        if is_current_timestamp_keyword(trimmed) {
            return Some(trimmed.to_string());
        }
        if trimmed.starts_with('(') && trimmed.ends_with(')') {
            return Some(trimmed.to_string());
        }
        return Some(format!("({trimmed})"));
    }

    if is_current_timestamp_keyword(raw) || is_mysql_numeric_type(data_type) {
        return Some(raw.to_string());
    }

    let escaped = raw.replace('\\', "\\\\").replace('\'', "''");
    Some(format!("'{escaped}'"))
}

/// Extracts an `ON UPDATE CURRENT_TIMESTAMP[(n)]` clause from `information_schema.COLUMNS.EXTRA`.
pub(crate) fn extract_on_update_expr(extra: &str) -> Option<String> {
    let lower = extra.to_ascii_lowercase();
    let needle = "on update ";
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find(needle) {
        let idx = search_from + rel;
        let at_boundary = idx == 0 || lower.as_bytes()[idx - 1].is_ascii_whitespace();
        if at_boundary {
            let after = lower[idx + needle.len()..].trim_start();
            let token = after.split_whitespace().next()?;
            if !token.is_empty() {
                return Some(token.to_ascii_uppercase());
            }
        }
        search_from = idx + needle.len();
    }
    None
}

/// Parses enum/set labels from a MySQL `COLUMN_TYPE` string like `enum('a','b')` or `set('x','y')`.
pub(crate) fn parse_mysql_enum_values(column_type: &str) -> Vec<String> {
    let Some((prefix, rest)) = column_type.trim().split_once('(') else {
        return Vec::new();
    };
    let prefix = prefix.trim_end();
    if !prefix.eq_ignore_ascii_case("enum") && !prefix.eq_ignore_ascii_case("set") {
        return Vec::new();
    }

    let mut values = Vec::new();
    let mut chars = rest.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            ')' => break,
            '\'' => {
                chars.next();
                let mut val = String::new();
                while let Some(ch) = chars.next() {
                    if ch == '\\' {
                        if let Some(escaped) = chars.next() {
                            val.push(match escaped {
                                'n' => '\n',
                                'r' => '\r',
                                't' => '\t',
                                '0' => '\0',
                                other => other,
                            });
                        }
                    } else if ch == '\'' {
                        if chars.peek() == Some(&'\'') {
                            chars.next();
                            val.push('\'');
                        } else {
                            break;
                        }
                    } else {
                        val.push(ch);
                    }
                }
                values.push(val);
            }
            _ => {
                chars.next();
            }
        }
    }
    values
}

#[async_trait]
impl DriverAdapter for MySqlDriver {
    fn engine(&self) -> EngineKind {
        self.engine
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
        let mut conn = self.pool.get_conn().await.map_err(my_err)?;
        let rows: Vec<Row> = conn
            .query("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME")
            .await
            .map_err(my_err)?;
        Ok(rows.iter().map(|r| text(r, 0)).collect())
    }

    async fn list_routines(&self, database: &str) -> Result<Vec<RoutineInfo>> {
        let db = self
            .effective_db(database)
            .ok_or_else(|| MantaError::Driver("no database selected".into()))?
            .to_string();
        let mut conn = self.pool.get_conn().await.map_err(my_err)?;
        let mut queries = vec![
            (
                "SELECT ROUTINE_TYPE, ROUTINE_NAME, NULL FROM information_schema.ROUTINES \
                 WHERE ROUTINE_SCHEMA = ?",
                None,
            ),
            (
                "SELECT 'TRIGGER', TRIGGER_NAME, EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS \
                 WHERE TRIGGER_SCHEMA = ?",
                Some(RoutineKind::Trigger),
            ),
            (
                "SELECT 'EVENT', EVENT_NAME, NULL FROM information_schema.EVENTS \
                 WHERE EVENT_SCHEMA = ?",
                Some(RoutineKind::Event),
            ),
        ];
        if self.engine == EngineKind::MariaDb {
            queries.push((
                "SELECT 'SEQUENCE', TABLE_NAME, NULL FROM information_schema.TABLES \
                 WHERE TABLE_SCHEMA = ? AND TABLE_TYPE = 'SEQUENCE'",
                Some(RoutineKind::Sequence),
            ));
        }
        let mut out = Vec::new();
        for (sql, fixed) in queries {
            let rows: Vec<Row> = conn.exec(sql, (db.as_str(),)).await.map_err(my_err)?;
            for r in &rows {
                let kind = fixed.unwrap_or(if text(r, 0) == "PROCEDURE" {
                    RoutineKind::Procedure
                } else {
                    RoutineKind::Function
                });
                out.push(RoutineInfo {
                    kind,
                    schema: Some(db.clone()),
                    name: text(r, 1),
                    signature: None,
                    table: r.get::<Option<String>, _>(2).flatten(),
                });
            }
        }
        out.sort_by(|a, b| {
            (a.kind as u8, &a.schema, &a.name).cmp(&(b.kind as u8, &b.schema, &b.name))
        });
        Ok(out)
    }

    async fn view_definition(
        &self,
        database: &str,
        _schema: Option<&str>,
        name: &str,
    ) -> Result<Option<String>> {
        let db = self
            .effective_db(database)
            .ok_or_else(|| MantaError::Driver("no database selected".into()))?
            .to_string();
        let (mut conn, _guard) = self.acquire(database).await?;
        let exists: Option<Row> = conn
            .exec_first(
                "SELECT 1 FROM information_schema.VIEWS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
                (&db, name),
            )
            .await
            .map_err(my_err)?;
        if exists.is_none() {
            return Ok(None);
        }
        let shown: Option<Row> = conn
            .query_first(format!(
                "SHOW CREATE VIEW {}",
                quote_qualified(self.engine, Some(&db), name)
            ))
            .await
            .map_err(my_err)?;
        Ok(shown.and_then(|r| {
            let cols: Vec<String> = r
                .columns_ref()
                .iter()
                .map(|c| c.name_str().into_owned())
                .collect();
            let vals: Vec<Option<String>> = (0..cols.len())
                .map(|i| r.get::<Option<String>, _>(i).flatten())
                .collect();
            show_create_ddl(&cols, &vals, "Create View")
        }))
    }

    async fn routine_definition(
        &self,
        database: &str,
        routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        let db = self
            .effective_db(database)
            .ok_or_else(|| MantaError::Driver("no database selected".into()))?
            .to_string();
        let name = routine.name.as_str();
        // (existence + properties query, SHOW CREATE keyword, DDL column, ROUTINE_TYPE bind)
        let (meta_sql, show, column, kind_arg) = match routine.kind {
            RoutineKind::Function | RoutineKind::Procedure => {
                let (t, show, col) = if routine.kind == RoutineKind::Function {
                    ("FUNCTION", "FUNCTION", "Create Function")
                } else {
                    ("PROCEDURE", "PROCEDURE", "Create Procedure")
                };
                (
                    "SELECT DTD_IDENTIFIER, SECURITY_TYPE, DEFINER, IS_DETERMINISTIC \
                     FROM information_schema.ROUTINES \
                     WHERE ROUTINE_SCHEMA = ? AND ROUTINE_NAME = ? AND ROUTINE_TYPE = ?",
                    show,
                    col,
                    Some(t),
                )
            }
            RoutineKind::Trigger => (
                "SELECT EVENT_OBJECT_TABLE, ACTION_TIMING, EVENT_MANIPULATION, ACTION_ORIENTATION, DEFINER \
                 FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = ? AND TRIGGER_NAME = ?",
                "TRIGGER",
                "SQL Original Statement",
                None,
            ),
            RoutineKind::Event => (
                "SELECT STATUS, EVENT_TYPE, CAST(INTERVAL_VALUE AS CHAR), INTERVAL_FIELD, CAST(EXECUTE_AT AS CHAR), DEFINER \
                 FROM information_schema.EVENTS WHERE EVENT_SCHEMA = ? AND EVENT_NAME = ?",
                "EVENT",
                "Create Event",
                None,
            ),
            RoutineKind::Sequence if self.engine == EngineKind::MariaDb => (
                "SELECT 1 FROM information_schema.TABLES \
                 WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND TABLE_TYPE = 'SEQUENCE'",
                "SEQUENCE",
                "Create Table",
                None,
            ),
            _ => return Ok(None),
        };
        let (mut conn, _guard) = self.acquire(database).await?;
        let meta: Option<Row> = conn
            .exec_first(
                meta_sql,
                [Some(db.as_str()), Some(name), kind_arg]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>(),
            )
            .await
            .map_err(my_err)?;
        let Some(meta) = meta else {
            return Ok(None);
        };
        let get = |i: usize| text(&meta, i);
        let props: Vec<(&str, String)> = match routine.kind {
            RoutineKind::Function | RoutineKind::Procedure => {
                let mut p = Vec::new();
                if routine.kind == RoutineKind::Function {
                    p.push(("returns", get(0)));
                }
                p.extend([
                    ("security", get(1)),
                    ("definer", get(2)),
                    ("deterministic", get(3)),
                ]);
                p
            }
            RoutineKind::Trigger => vec![
                ("table", get(0)),
                ("timing", get(1)),
                ("events", get(2)),
                ("level", get(3)),
                ("definer", get(4)),
            ],
            RoutineKind::Event => {
                let schedule = if get(1) == "RECURRING" {
                    format!("RECURRING EVERY {} {}", get(2), get(3))
                } else {
                    format!("{} AT {}", get(1), get(4))
                };
                vec![
                    ("status", get(0)),
                    ("schedule", schedule),
                    ("definer", get(5)),
                ]
            }
            _ => Vec::new(),
        };
        let shown: Option<Row> = conn
            .query_first(format!(
                "SHOW CREATE {show} {}",
                quote_qualified(self.engine, Some(&db), name)
            ))
            .await
            .map_err(my_err)?;
        let ddl = shown.and_then(|r| {
            let cols: Vec<String> = r
                .columns_ref()
                .iter()
                .map(|c| c.name_str().into_owned())
                .collect();
            let vals: Vec<Option<String>> = (0..cols.len())
                .map(|i| r.get::<Option<String>, _>(i).flatten())
                .collect();
            show_create_ddl(&cols, &vals, column)
        });
        Ok(Some(RoutineDefinition {
            ddl,
            properties: props.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        }))
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let db = self
            .effective_db(database)
            .ok_or_else(|| MantaError::Driver("no database selected".into()))?
            .to_string();
        let mut conn = self.pool.get_conn().await.map_err(my_err)?;
        let tables: Vec<Row> = conn
            .exec(
                "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES \
                 WHERE TABLE_SCHEMA = ? AND (? IS NULL OR TABLE_NAME = ?) ORDER BY TABLE_NAME",
                (db.as_str(), object, object),
            )
            .await
            .map_err(my_err)?;
        if let Some(o) = object
            && tables.is_empty()
        {
            return Err(MantaError::Driver(format!("object not found: {o}")));
        }
        // One query per metadata kind for the whole database instead of several per table:
        // each round trip to a remote server costs far more than the rows it returns.
        let mut objects: Vec<ObjectSchema> = tables
            .iter()
            .map(|t| ObjectSchema {
                name: text(t, 0),
                schema: Some(db.clone()),
                kind: if text(t, 1).contains("VIEW") {
                    "view"
                } else {
                    "table"
                }
                .to_string(),
                columns: Vec::new(),
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            })
            .collect();
        let by_name: std::collections::HashMap<String, usize> = objects
            .iter()
            .enumerate()
            .map(|(i, o)| (o.name.clone(), i))
            .collect();
        // Exact name first; a case-insensitive match covers servers whose metadata views
        // disagree on table-name case (`lower_case_table_names = 2`).
        let slot = |name: &str| {
            by_name.get(name).copied().or_else(|| {
                by_name
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, &i)| i)
            })
        };
        let cols: Vec<Row> = conn
            .exec(
                "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY, COLUMN_DEFAULT, EXTRA, DATA_TYPE \
                 FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = ? AND (? IS NULL OR TABLE_NAME = ?) \
                 ORDER BY TABLE_NAME, ORDINAL_POSITION",
                (db.as_str(), object, object),
            )
            .await
            .map_err(my_err)?;
        for r in &cols {
            let Some(i) = slot(&text(r, 0)) else {
                continue;
            };
            let raw_default = r.get::<Option<String>, _>(5).flatten();
            let extra = text(r, 6);
            let extra_lower = extra.to_ascii_lowercase();
            let bare_type = text(r, 7);
            let column_type = text(r, 2);
            let enum_values = parse_mysql_enum_values(&column_type);
            objects[i].columns.push(ColumnInfo {
                name: text(r, 1),
                data_type: column_type,
                nullable: text(r, 3) == "YES",
                is_primary_key: text(r, 4) == "PRI",
                default_value: normalize_mysql_default(
                    self.engine,
                    raw_default.as_deref(),
                    &bare_type,
                    &extra,
                ),
                is_auto_generated: extra_lower.contains("auto_increment"),
                origin: None,
                is_generated: extra_lower
                    .split(|c: char| c.is_ascii_whitespace() || c == ',')
                    .any(|w| w == "generated"),
                on_update_expr: extract_on_update_expr(&extra),
                enum_values,
            });
        }
        let idx: Vec<Row> = conn
            .exec(
                "SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, COLUMN_NAME FROM information_schema.STATISTICS \
                 WHERE TABLE_SCHEMA = ? AND (? IS NULL OR TABLE_NAME = ?) \
                 ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX",
                (db.as_str(), object, object),
            )
            .await
            .map_err(my_err)?;
        for r in &idx {
            let Some(i) = slot(&text(r, 0)) else {
                continue;
            };
            let indexes = &mut objects[i].indexes;
            let iname = text(r, 1);
            if indexes.last().is_none_or(|i| i.name != iname) {
                indexes.push(IndexInfo {
                    is_unique: r.get::<i64, _>(2).unwrap_or(1) == 0,
                    is_primary: iname == "PRIMARY",
                    name: iname,
                    columns: Vec::new(),
                    constraint_name: None,
                    is_immutable: false,
                });
            }
            indexes.last_mut().expect("pushed").columns.push(text(r, 3));
        }
        let fks: Vec<Row> = conn
            .exec(
                "SELECT kcu.TABLE_NAME, kcu.CONSTRAINT_NAME, kcu.COLUMN_NAME, kcu.REFERENCED_TABLE_NAME, \
                        kcu.REFERENCED_COLUMN_NAME, kcu.REFERENCED_TABLE_SCHEMA, \
                        rc.DELETE_RULE, rc.UPDATE_RULE \
                 FROM information_schema.KEY_COLUMN_USAGE kcu \
                 LEFT JOIN information_schema.REFERENTIAL_CONSTRAINTS rc \
                   ON rc.CONSTRAINT_SCHEMA = kcu.CONSTRAINT_SCHEMA \
                  AND rc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME \
                 WHERE kcu.TABLE_SCHEMA = ? AND (? IS NULL OR kcu.TABLE_NAME = ?) \
                   AND kcu.REFERENCED_TABLE_NAME IS NOT NULL \
                 ORDER BY kcu.TABLE_NAME, kcu.CONSTRAINT_NAME, kcu.ORDINAL_POSITION",
                (db.as_str(), object, object),
            )
            .await
            .map_err(my_err)?;
        for r in &fks {
            let Some(i) = slot(&text(r, 0)) else {
                continue;
            };
            let foreign_keys = &mut objects[i].foreign_keys;
            let fname = text(r, 1);
            if foreign_keys
                .last()
                .is_none_or(|f| f.name.as_deref() != Some(&fname))
            {
                foreign_keys.push(ForeignKeyInfo {
                    name: Some(fname),
                    columns: Vec::new(),
                    referenced_table: text(r, 3),
                    referenced_columns: Vec::new(),
                    referenced_database: Some(text(r, 5)),
                    on_delete: r
                        .get::<Option<String>, _>(6)
                        .flatten()
                        .filter(|s| !s.is_empty()),
                    on_update: r
                        .get::<Option<String>, _>(7)
                        .flatten()
                        .filter(|s| !s.is_empty()),
                });
            }
            let fk = foreign_keys.last_mut().expect("pushed");
            fk.columns.push(text(r, 2));
            fk.referenced_columns.push(text(r, 4));
        }
        Ok(SchemaSummary {
            database: db,
            objects,
        })
    }

    async fn referencing_keys(&self, database: &str, object: &str) -> Result<Vec<ReferencingKey>> {
        let db = self
            .effective_db(database)
            .ok_or_else(|| MantaError::Driver("no database selected".into()))?
            .to_string();
        let mut conn = self.pool.get_conn().await.map_err(my_err)?;
        let rows: Vec<Row> = conn
            .exec(
                "SELECT TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_COLUMN_NAME \
                 FROM information_schema.KEY_COLUMN_USAGE \
                 WHERE REFERENCED_TABLE_SCHEMA = ? AND REFERENCED_TABLE_NAME = ? \
                 ORDER BY TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION",
                (db.as_str(), object),
            )
            .await
            .map_err(my_err)?;
        let mut out: Vec<ReferencingKey> = Vec::new();
        for r in &rows {
            let schema = text(r, 0);
            let table = text(r, 1);
            let cname = text(r, 2);
            let same = out.last().is_some_and(|k| {
                k.database.as_deref() == Some(schema.as_str())
                    && k.table == table
                    && k.name.as_deref() == Some(cname.as_str())
            });
            if !same {
                out.push(ReferencingKey {
                    name: Some(cname),
                    table,
                    database: Some(schema),
                    columns: Vec::new(),
                    referenced_columns: Vec::new(),
                });
            }
            let key = out.last_mut().expect("pushed");
            key.columns.push(text(r, 3));
            key.referenced_columns.push(text(r, 4));
        }
        Ok(out)
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let schema = self.effective_db(database).map(str::to_string);
        // The raw `filter` is embedded in the SQL: only ever run it read-only.
        let (sql, count_sql) = build_page_sql_in(self.engine, schema.as_deref(), &req);
        let mut results = self
            .read_only(database, &[(sql, None), (count_sql, None)])
            .await?;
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
            } => build_select_sql_in(
                self.engine,
                self.effective_db(database),
                &object,
                filter.as_deref(),
                &sort,
            ),
        };
        let (mut conn, mut exec) = self.acquire(database).await?;
        // Same lifecycle as `read_only`; the guard is disarmed however the body ends.
        let streamed = match enter_read_only(&mut conn).await {
            Ok(()) => run_stream(&mut conn, &self.opts, &sql, batch, &tx).await,
            Err(e) => Err(e),
        };
        exec.finish();
        let restored = leave_read_only(conn).await;
        let sent = streamed?;
        restored.map_err(my_err)?;
        Ok(sent)
    }

    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let mut r = self
            .read_only(database, &[(query.to_string(), limit)])
            .await?;
        Ok(r.pop().expect("one result"))
    }

    /// `rows_affected` is the sum of the affected-row counts of every statement in the batch
    /// (matched rows, `CLIENT_FOUND_ROWS`); `SELECT`s contribute 0.
    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let (mut conn, mut exec) = self.acquire(database).await?;
        let start = Instant::now();
        let ran: Result<u64> = async {
            let mut result = conn.query_iter(statement).await.map_err(my_err)?;
            let mut total = 0u64;
            // Moving past a result set makes the connection report the *next* set's count,
            // so read it at the top of each iteration.
            loop {
                total += result.affected_rows();
                if result.is_empty() {
                    break;
                }
                result.collect::<Row>().await.map_err(my_err)?;
            }
            Ok(total)
        }
        .await;
        exec.finish();
        let rows_affected = match ran {
            Ok(n) => n,
            Err(e) => {
                let _ = conn.query_drop("ROLLBACK").await;
                return Err(e);
            }
        };
        // Changing transaction characteristics is an error exactly while a transaction is open
        // (MySQL and MariaDB alike); READ WRITE is the default, so the idle case is a no-op.
        match conn.query_drop("SET TRANSACTION READ WRITE").await {
            Ok(()) => Ok(QueryResult {
                rows_affected,
                execution_time_ms: start.elapsed().as_millis() as u64,
                ..Default::default()
            }),
            Err(e) if server_code(&e) == Some(ER_CANT_CHANGE_TX_CHARACTERISTICS) => {
                let _ = conn.query_drop("ROLLBACK").await;
                Err(MantaError::QueryRejected(
                    "statement left a transaction open".into(),
                ))
            }
            Err(e) => {
                let _ = conn.query_drop("ROLLBACK").await;
                Err(my_err(e))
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
        let (mut conn, mut exec) = self.acquire(database).await?;
        let start = Instant::now();

        let out: Result<ScriptRunResult> = async {
            if wrap_tx {
                conn.query_drop("START TRANSACTION").await.map_err(my_err)?;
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
                let conn_id = conn.id();
                let mut result = match conn.query_iter(sql).await {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = conn.query_drop("ROLLBACK").await;
                        return Err(MantaError::Driver(format!(
                            "Statement #{stmt_num} failed: {}",
                            my_err(e)
                        )));
                    }
                };
                let cols = result.columns();
                let columns: Vec<ColumnInfo> = cols
                    .as_deref()
                    .map(|c| c.iter().map(column_info).collect())
                    .unwrap_or_default();
                if !columns.is_empty() {
                    let mut rows = Vec::new();
                    let mut truncated = false;
                    loop {
                        match result.next().await {
                            Ok(Some(row)) => {
                                if row_limit.is_some_and(|l| rows.len() >= l) {
                                    truncated = true;
                                    break;
                                }
                                rows.push(convert_row(&row));
                            }
                            Ok(None) => break,
                            Err(e) => {
                                let _ = result.drop_result().await;
                                let _ = conn.query_drop("ROLLBACK").await;
                                return Err(MantaError::Driver(format!(
                                    "Statement #{stmt_num} failed: {}",
                                    my_err(e)
                                )));
                            }
                        }
                    }
                    if truncated {
                        kill_and_drain(&self.opts, conn_id, result).await;
                    } else if let Err(e) = result.drop_result().await {
                        let _ = conn.query_drop("ROLLBACK").await;
                        return Err(MantaError::Driver(format!(
                            "Statement #{stmt_num} failed: {}",
                            my_err(e)
                        )));
                    }
                    let elapsed_ms = stmt_start.elapsed().as_millis() as u64;
                    let qr = QueryResult {
                        columns,
                        rows,
                        rows_affected: 0,
                        execution_time_ms: elapsed_ms,
                        truncated,
                        total_count: None,
                        row_ids: Vec::new(),
                    };
                    outcomes.push(ScriptStatementOutcome {
                        index: stmt_num,
                        sql_preview: script_sql_preview(sql),
                        rows_affected: 0,
                        execution_time_ms: elapsed_ms,
                        result: Some(qr.clone()),
                    });
                    last_result = Some(qr);
                } else {
                    let mut stmt_affected = 0u64;
                    loop {
                        stmt_affected += result.affected_rows();
                        if result.is_empty() {
                            break;
                        }
                        if let Err(e) = result.collect::<Row>().await {
                            let _ = conn.query_drop("ROLLBACK").await;
                            return Err(MantaError::Driver(format!(
                                "Statement #{stmt_num} failed: {}",
                                my_err(e)
                            )));
                        }
                    }
                    total_rows_affected += stmt_affected;
                    outcomes.push(ScriptStatementOutcome {
                        index: stmt_num,
                        sql_preview: script_sql_preview(sql),
                        rows_affected: stmt_affected,
                        execution_time_ms: stmt_start.elapsed().as_millis() as u64,
                        result: None,
                    });
                }
                executed += 1;
            }

            if wrap_tx {
                if let Err(e) = conn.query_drop("COMMIT").await {
                    let _ = conn.query_drop("ROLLBACK").await;
                    return Err(my_err(e));
                }
            } else {
                match conn.query_drop("SET TRANSACTION READ WRITE").await {
                    Ok(()) => {}
                    Err(e) if server_code(&e) == Some(ER_CANT_CHANGE_TX_CHARACTERISTICS) => {
                        let _ = conn.query_drop("ROLLBACK").await;
                        return Err(MantaError::QueryRejected(
                            "script left a transaction open".into(),
                        ));
                    }
                    Err(e) => {
                        let _ = conn.query_drop("ROLLBACK").await;
                        return Err(my_err(e));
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
        // Always disconnect so script-level session variables never leak back into the pool.
        let _ = conn.disconnect().await;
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
        let (mut conn, mut exec) = self.acquire(database).await?;
        let schema = self.effective_db(database).map(str::to_string);
        // Dropping `tx` on error rolls everything back.
        // The guard is disarmed however the body ends: only a dropped future may cancel.
        let out: Result<u64> = async {
            let mut tx = conn
                .start_transaction(TxOpts::default())
                .await
                .map_err(my_err)?;
            let mut affected = 0u64;
            for mutation in mutations {
                let built: Result<(String, Vec<MyValue>)> = match mutation {
                    RowMutation::Insert(insert) => Ok((
                        build_insert_sql_in(self.engine, schema.as_deref(), table, insert),
                        insert.values.iter().map(|(_, v)| to_my(v)).collect(),
                    )),
                    RowMutation::Update(edit) => {
                        build_edit_sql_in(self.engine, schema.as_deref(), table, edit).map(|sql| {
                            let params = edit_bind_values(edit).into_iter().map(to_my).collect();
                            (sql, params)
                        })
                    }
                    RowMutation::Delete(delete) => {
                        build_delete_sql_in(self.engine, schema.as_deref(), table, delete).map(
                            |sql| {
                                let params =
                                    delete_bind_values(delete).into_iter().map(to_my).collect();
                                (sql, params)
                            },
                        )
                    }
                };
                let (sql, params) = match built {
                    Ok(pair) => pair,
                    Err(e) => {
                        let _ = tx.rollback().await;
                        return Err(e);
                    }
                };
                let result = match tx.exec_iter(sql, Params::Positional(params)).await {
                    Ok(result) => result,
                    Err(e) => {
                        let _ = tx.rollback().await;
                        return Err(my_err(e));
                    }
                };
                affected += result.affected_rows();
                if let Err(e) = result.drop_result().await {
                    let _ = tx.rollback().await;
                    return Err(my_err(e));
                }
            }
            tx.commit().await.map_err(my_err)?;
            Ok(affected)
        }
        .await;
        exec.finish();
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
        let (mut conn, mut exec) = self.acquire(database).await?;
        let schema = self.effective_db(database).map(str::to_string);
        let cap = batch_row_cap(self.engine, plan.columns.len(), 500);
        let single_sql = build_batch_insert_sql_in(
            self.engine,
            schema.as_deref(),
            &plan.target_table,
            &plan.columns,
            1,
        )?;
        let drop_sql = drop_table_if_exists_sql(self.engine, schema.as_deref(), &plan.target_table);
        let mut created_table = false;

        let out: Result<RowImportOutcome> = async {
            if let Some(ddl) = &plan.create_table_sql {
                conn.query_drop(ddl).await.map_err(my_err)?;
                created_table = true;
            }
            if plan.single_transaction {
                conn.query_drop("START TRANSACTION").await.map_err(my_err)?;
            }

            let mut total_inserted = 0u64;
            let mut total_failed = 0u64;

            loop {
                match rx.recv().await {
                    None => {
                        if plan.single_transaction {
                            let _ = conn.query_drop("ROLLBACK").await;
                        }
                        if created_table {
                            let _ = conn.query_drop(&drop_sql).await;
                        }
                        return Err(MantaError::Cancelled);
                    }
                    Some(ImportBatchMsg::Finish) => {
                        if plan.single_transaction {
                            conn.query_drop("COMMIT").await.map_err(my_err)?;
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
                                conn.query_drop("SAVEPOINT manta_imp_batch")
                                    .await
                                    .map_err(my_err)?;
                            }
                            let batch_sql = build_batch_insert_sql_in(
                                self.engine,
                                schema.as_deref(),
                                &plan.target_table,
                                &plan.columns,
                                slice.len(),
                            )?;
                            let params: Vec<MyValue> = slice
                                .iter()
                                .flat_map(|r| r.values.iter().map(to_my))
                                .collect();
                            match conn.exec_drop(&batch_sql, Params::Positional(params)).await {
                                Ok(()) => {
                                    if use_sp {
                                        conn.query_drop("RELEASE SAVEPOINT manta_imp_batch")
                                            .await
                                            .map_err(my_err)?;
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
                                            let _ = conn.query_drop("ROLLBACK").await;
                                        }
                                        if created_table {
                                            let _ = conn.query_drop(&drop_sql).await;
                                        }
                                        return Err(MantaError::Cancelled);
                                    }
                                }
                                Err(batch_err) => {
                                    if use_sp {
                                        let _ = conn
                                            .query_drop("ROLLBACK TO SAVEPOINT manta_imp_batch")
                                            .await;
                                        let _ = conn
                                            .query_drop("RELEASE SAVEPOINT manta_imp_batch")
                                            .await;
                                    }
                                    match plan.on_error {
                                        RowErrorPolicy::Rollback => {
                                            let mut fatal = FailedRow {
                                                row_number: slice[0].row_number,
                                                error: my_err(batch_err).to_string(),
                                            };
                                            if conn
                                                .query_drop("SAVEPOINT manta_imp_probe")
                                                .await
                                                .is_ok()
                                            {
                                                for row in slice {
                                                    let p: Vec<MyValue> =
                                                        row.values.iter().map(to_my).collect();
                                                    if let Err(e) = conn
                                                        .exec_drop(
                                                            &single_sql,
                                                            Params::Positional(p),
                                                        )
                                                        .await
                                                    {
                                                        fatal = FailedRow {
                                                            row_number: row.row_number,
                                                            error: my_err(e).to_string(),
                                                        };
                                                        break;
                                                    }
                                                }
                                                let _ = conn
                                                    .query_drop(
                                                        "ROLLBACK TO SAVEPOINT manta_imp_probe",
                                                    )
                                                    .await;
                                                let _ = conn
                                                    .query_drop("RELEASE SAVEPOINT manta_imp_probe")
                                                    .await;
                                            }
                                            if plan.single_transaction {
                                                let _ = conn.query_drop("ROLLBACK").await;
                                            }
                                            if created_table {
                                                let _ = conn.query_drop(&drop_sql).await;
                                            }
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
                                                let p: Vec<MyValue> =
                                                    row.values.iter().map(to_my).collect();
                                                match conn
                                                    .exec_drop(&single_sql, Params::Positional(p))
                                                    .await
                                                {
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
                                                        return Ok(RowImportOutcome {
                                                            inserted: total_inserted,
                                                            failed_count: total_failed + 1,
                                                            rolled_back: false,
                                                            fatal_error: Some(FailedRow {
                                                                row_number: row.row_number,
                                                                error: my_err(e).to_string(),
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
                                                    conn.query_drop("SAVEPOINT manta_imp_row")
                                                        .await
                                                        .map_err(my_err)?;
                                                }
                                                let p: Vec<MyValue> =
                                                    row.values.iter().map(to_my).collect();
                                                match conn
                                                    .exec_drop(&single_sql, Params::Positional(p))
                                                    .await
                                                {
                                                    Ok(()) => {
                                                        if use_sp {
                                                            conn.query_drop(
                                                                "RELEASE SAVEPOINT manta_imp_row",
                                                            )
                                                            .await
                                                            .map_err(my_err)?;
                                                        }
                                                        batch_ok += 1;
                                                        total_inserted += 1;
                                                    }
                                                    Err(e) => {
                                                        if use_sp {
                                                            let _ = conn
                                                                .query_drop(
                                                                    "ROLLBACK TO SAVEPOINT manta_imp_row",
                                                                )
                                                                .await;
                                                            let _ = conn
                                                                .query_drop(
                                                                    "RELEASE SAVEPOINT manta_imp_row",
                                                                )
                                                                .await;
                                                        }
                                                        total_failed += 1;
                                                        failed_rows.push(FailedRow {
                                                            row_number: row.row_number,
                                                            error: my_err(e).to_string(),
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
                                                    let _ = conn.query_drop("ROLLBACK").await;
                                                }
                                                if created_table {
                                                    let _ = conn.query_drop(&drop_sql).await;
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
        if out.is_err() {
            let _ = conn.disconnect().await;
        }
        out
    }

    async fn import_sql(
        &self,
        database: &str,
        single_transaction: bool,
        continue_on_error: bool,
        mut rx: tokio::sync::mpsc::Receiver<SqlStreamMsg>,
        progress_tx: tokio::sync::mpsc::Sender<SqlImportProgress>,
    ) -> Result<SqlImportOutcome> {
        let (mut conn, mut exec) = self.acquire(database).await?;

        let out: Result<SqlImportOutcome> = async {
            if single_transaction {
                conn.query_drop("START TRANSACTION").await.map_err(my_err)?;
            }
            let mut executed = 0u64;
            let mut failed_count = 0u64;

            loop {
                match rx.recv().await {
                    None => {
                        let _ = conn.query_drop("ROLLBACK").await;
                        return Err(MantaError::Cancelled);
                    }
                    Some(SqlStreamMsg::Finish) => {
                        if single_transaction {
                            conn.query_drop("COMMIT").await.map_err(my_err)?;
                        }
                        return Ok(SqlImportOutcome {
                            executed,
                            failed_count,
                            rolled_back: false,
                            fatal_error: None,
                        });
                    }
                    Some(SqlStreamMsg::Statement(SqlChunk { index, line, sql })) => {
                        let ran: Result<()> = async {
                            let mut res = conn.query_iter(&sql).await.map_err(my_err)?;
                            while !res.is_empty() {
                                res.collect::<Row>().await.map_err(my_err)?;
                            }
                            Ok(())
                        }
                        .await;
                        match ran {
                            Ok(()) => {
                                executed += 1;
                                if progress_tx
                                    .send(SqlImportProgress {
                                        executed: 1,
                                        failed: None,
                                    })
                                    .await
                                    .is_err()
                                {
                                    let _ = conn.query_drop("ROLLBACK").await;
                                    return Err(MantaError::Cancelled);
                                }
                            }
                            Err(e) => {
                                let failed = FailedStatement {
                                    index,
                                    line,
                                    snippet: my_sql_snippet(&sql),
                                    error: e.to_string(),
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
                                        let _ = conn.query_drop("ROLLBACK").await;
                                        return Err(MantaError::Cancelled);
                                    }
                                } else {
                                    let _ = conn.query_drop("ROLLBACK").await;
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
        // Always disconnect rather than returning to pool so dump session variables
        // (`SET FOREIGN_KEY_CHECKS=0`, etc.) never leak.
        let _ = conn.disconnect().await;
        out
    }

    async fn close(&self) -> Result<()> {
        self.execs.clear();
        drop(self.tunnel.lock().unwrap_or_else(|e| e.into_inner()).take());
        self.pool.clone().disconnect().await.map_err(my_err)
    }
}

fn drop_table_if_exists_sql(engine: EngineKind, schema: Option<&str>, table: &str) -> String {
    format!(
        "DROP TABLE IF EXISTS {}",
        quote_qualified(engine, schema, table)
    )
}

fn my_sql_snippet(sql: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_create_ddl_null_is_none() {
        let cols: Vec<String> = ["Procedure", "sql_mode", "Create Procedure"]
            .map(String::from)
            .to_vec();
        let row =
            |ddl: Option<&str>| vec![Some("p".into()), Some("".into()), ddl.map(String::from)];
        assert_eq!(show_create_ddl(&cols, &row(None), "Create Procedure"), None);
        assert_eq!(
            show_create_ddl(&cols, &row(Some("CREATE x")), "Create Procedure"),
            Some("CREATE x".into())
        );
        assert_eq!(
            show_create_ddl(&cols, &row(Some("CREATE x")), "Create Event"),
            None
        );
    }

    #[test]
    fn drop_table_if_exists_quotes_schema_and_table() {
        assert_eq!(
            drop_table_if_exists_sql(EngineKind::MySql, Some("shop"), "bad`tbl"),
            "DROP TABLE IF EXISTS `shop`.`bad``tbl`"
        );
        assert_eq!(
            drop_table_if_exists_sql(EngineKind::MariaDb, None, "items"),
            "DROP TABLE IF EXISTS `items`"
        );
    }

    #[test]
    fn normalize_mysql_default_handles_mysql8_and_mariadb_cases() {
        assert_eq!(
            normalize_mysql_default(EngineKind::MySql, Some("O'Brien"), "varchar(64)", ""),
            Some("'O''Brien'".to_string())
        );
        assert_eq!(
            normalize_mysql_default(EngineKind::MySql, Some(""), "varchar(64)", ""),
            Some("''".to_string())
        );
        assert_eq!(
            normalize_mysql_default(EngineKind::MySql, Some("42"), "int", ""),
            Some("42".to_string())
        );
        assert_eq!(
            normalize_mysql_default(
                EngineKind::MySql,
                Some("uuid()"),
                "varchar(36)",
                "DEFAULT_GENERATED"
            ),
            Some("(uuid())".to_string())
        );
        assert_eq!(
            normalize_mysql_default(
                EngineKind::MySql,
                Some("CURRENT_TIMESTAMP"),
                "timestamp",
                "DEFAULT_GENERATED"
            ),
            Some("CURRENT_TIMESTAMP".to_string())
        );
        assert_eq!(
            normalize_mysql_default(EngineKind::MariaDb, Some("'anon'"), "varchar(64)", ""),
            Some("'anon'".to_string())
        );
        assert_eq!(
            normalize_mysql_default(EngineKind::MariaDb, Some("NULL"), "varchar(64)", ""),
            None
        );
    }

    #[test]
    fn extract_on_update_expr_captures_current_timestamp_variants() {
        assert_eq!(
            extract_on_update_expr("DEFAULT_GENERATED on update CURRENT_TIMESTAMP"),
            Some("CURRENT_TIMESTAMP".to_string())
        );
        assert_eq!(
            extract_on_update_expr("on update current_timestamp(6)"),
            Some("CURRENT_TIMESTAMP(6)".to_string())
        );
        assert_eq!(extract_on_update_expr("DEFAULT_GENERATED"), None);
    }

    #[test]
    fn parse_mysql_enum_and_set_handles_commas_and_escaped_quotes() {
        assert_eq!(
            parse_mysql_enum_values("enum('pending','a,b','it''s','x\\'y')"),
            vec!["pending", "a,b", "it's", "x'y"]
        );
        assert_eq!(
            parse_mysql_enum_values("set('read','write')"),
            vec!["read", "write"]
        );
        assert!(parse_mysql_enum_values("varchar(255)").is_empty());
    }
}
