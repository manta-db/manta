//! MySQL / MariaDB / Apache Doris / StarRocks driver on a `mysql_async` pool, with optional
//! SSH tunnel and rustls TLS (ring provider; see [`build_ssl_opts`]).
//!
//! Read layer (layer 2):
//! - MySQL / MariaDB (`supports_transactions`): every read runs as
//!   `SET SESSION TRANSACTION READ ONLY` + `START TRANSACTION READ ONLY` -> prepared statement
//!   (`COM_STMT_PREPARE`) -> `ROLLBACK` + `SET SESSION TRANSACTION READ WRITE`. Preparing stops
//!   multi-statement `COMMIT` escapes.
//! - Apache Doris / StarRocks (`!supports_transactions`, `enforces_classifier_on_read`):
//!   `COM_RESET_CONNECTION` is disabled, read-only session/transaction SQL is omitted, reads use
//!   text protocol (`COM_QUERY`) because FEs reject `COM_STMT_PREPARE` for `SHOW`/`DESCRIBE`/
//!   `EXPLAIN`/catalog queries, and `QueryClassifier` enforces single-statement `StatementKind::Read`
//!   before any read query reaches the wire.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, ColumnOrigin, DataModel, DriverAdapter, DriverCapabilities, FailedRow,
    FailedStatement, ForeignKeyInfo, ImportBatchMsg, ImportedRow, IndexInfo, ObjectSchema,
    PageRequest, QueryResult, ReadBatch, ReadSource, ReferencingKey, RoutineDefinition,
    RoutineInfo, RoutineKind, RowErrorPolicy, RowImportOutcome, RowImportPlan, RowImportProgress,
    RowMutation, SchemaSummary, ScriptRunResult, ScriptStatementOutcome, SqlChunk,
    SqlImportOutcome, SqlImportProgress, SqlStreamMsg, Value, script_sql_preview,
};
use manta_core::{MantaError, Result};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::{Protocol, Queryable};
use mysql_async::{
    ClientIdentity, Column, Conn, Opts, OptsBuilder, Params, Pool, PoolConstraints, PoolOpts, Row,
    SslOpts, TextProtocol, TxOpts, Value as MyValue,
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
const ER_BAD_FIELD_ERROR: u16 = 1054;
const ER_UNKNOWN_TABLE: u16 = 1109;
const ER_NO_SUCH_TABLE: u16 = 1146;
const BINARY_CHARSET: u16 = 63;
const POOL_SIZE: usize = 8;

/// Wire/catalog dialect flavor parameterized within [`MySqlDriver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(feature = "doris", feature = "starrocks")), allow(dead_code))]
pub(crate) enum MySqlFlavor {
    MySql,
    MariaDb,
    Doris,
    StarRocks,
}

impl MySqlFlavor {
    pub(crate) fn from_engine(engine: EngineKind) -> Result<Self> {
        match engine {
            EngineKind::MySql => Ok(Self::MySql),
            EngineKind::MariaDb => Ok(Self::MariaDb),
            #[cfg(feature = "doris")]
            EngineKind::Doris => Ok(Self::Doris),
            #[cfg(not(feature = "doris"))]
            EngineKind::Doris => Err(MantaError::Unsupported(
                "Doris driver support is not enabled in this build".into(),
            )),
            #[cfg(feature = "starrocks")]
            EngineKind::StarRocks => Ok(Self::StarRocks),
            #[cfg(not(feature = "starrocks"))]
            EngineKind::StarRocks => Err(MantaError::Unsupported(
                "StarRocks driver support is not enabled in this build".into(),
            )),
            other => Err(MantaError::Unsupported(format!(
                "MySqlDriver does not handle engine {other:?}"
            ))),
        }
    }

    pub(crate) fn capabilities(self) -> DriverCapabilities {
        match self {
            Self::MySql | Self::MariaDb => DriverCapabilities {
                data_model: DataModel::Tabular,
                supports_schemas: false,
                supports_transactions: true,
                supports_explain: true,
                supports_cancel: true,
                supports_inline_edit: true,
                supports_pagination: true,
            },
            Self::Doris | Self::StarRocks => DriverCapabilities {
                data_model: DataModel::Tabular,
                supports_schemas: false,
                supports_transactions: false,
                supports_explain: true,
                supports_cancel: true,
                supports_inline_edit: false,
                supports_pagination: true,
            },
        }
    }

    pub(crate) fn resets_connection(self) -> bool {
        match self {
            Self::MySql | Self::MariaDb => true,
            // Apache Doris and StarRocks FEs do not support COM_RESET_CONNECTION (opcode 0x1f).
            Self::Doris | Self::StarRocks => false,
        }
    }

    pub(crate) fn supports_transactions(self) -> bool {
        match self {
            Self::MySql | Self::MariaDb => true,
            // Doris and StarRocks FEs do not support MySQL read-only session/tx statements reliably.
            Self::Doris | Self::StarRocks => false,
        }
    }

    pub(crate) fn uses_prepared_read(self) -> bool {
        match self {
            Self::MySql | Self::MariaDb => true,
            // Doris and StarRocks FEs reject COM_STMT_PREPARE on SHOW/DESCRIBE/EXPLAIN and
            // many analytical/catalog queries; read safety is enforced via QueryClassifier.
            Self::Doris | Self::StarRocks => false,
        }
    }

    pub(crate) fn enforces_classifier_on_read(self) -> bool {
        match self {
            Self::MySql | Self::MariaDb => false,
            Self::Doris | Self::StarRocks => true,
        }
    }

    pub(crate) fn supports_routines(self) -> bool {
        match self {
            Self::MySql | Self::MariaDb => true,
            Self::Doris | Self::StarRocks => false,
        }
    }

    pub(crate) fn supports_sequences(self) -> bool {
        match self {
            Self::MariaDb => true,
            Self::MySql | Self::Doris | Self::StarRocks => false,
        }
    }

    pub(crate) fn supports_foreign_keys(self) -> bool {
        match self {
            Self::MySql | Self::MariaDb => true,
            Self::Doris | Self::StarRocks => false,
        }
    }
}

pub(crate) fn pool_opts_for_flavor(flavor: MySqlFlavor) -> PoolOpts {
    PoolOpts::default()
        .with_constraints(PoolConstraints::new(0, POOL_SIZE).expect("0 <= max"))
        .with_reset_connection(flavor.resets_connection())
}

pub(crate) fn default_host_for_cfg(cfg: &ConnectionConfig) -> String {
    cfg.host
        .clone()
        .or_else(|| cfg.engine.spec().default_host.map(str::to_string))
        .unwrap_or_else(|| "localhost".into())
}

pub(crate) fn default_port_for_cfg(cfg: &ConnectionConfig) -> u16 {
    cfg.port.or(cfg.engine.spec().default_port).unwrap_or(3306)
}

pub(crate) fn is_internal_database(flavor: MySqlFlavor, name: &str) -> bool {
    match flavor {
        MySqlFlavor::MySql | MySqlFlavor::MariaDb => false,
        MySqlFlavor::Doris | MySqlFlavor::StarRocks => matches!(
            name.to_ascii_lowercase().as_str(),
            "__internal_schema"
                | "_statistics_"
                | "information_schema"
                | "mysql"
                | "performance_schema"
                | "sys"
        ),
    }
}

pub(crate) fn filter_databases(flavor: MySqlFlavor, dbs: Vec<String>) -> Vec<String> {
    dbs.into_iter()
        .filter(|db| !is_internal_database(flavor, db))
        .collect()
}

pub(crate) fn validate_read_query(
    flavor: MySqlFlavor,
    engine: EngineKind,
    query: &str,
) -> Result<()> {
    if flavor.enforces_classifier_on_read() {
        let classification = QueryClassifier::classify(engine, query);
        if classification.kind != StatementKind::Read || classification.statement_count != 1 {
            return Err(MantaError::QueryRejected(
                "read-only execution rejected a non-read or multi-statement query".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn quote_mysql_literal(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('\'', "''")
        .replace('\0', "\\0")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\x1a', "\\Z");
    format!("'{escaped}'")
}

pub(crate) fn value_to_mysql_literal(v: &Value) -> String {
    use std::fmt::Write;
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => if *b { "1" } else { "0" }.into(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => {
            if f.is_finite() {
                f.to_string()
            } else {
                "NULL".into()
            }
        }
        Value::Text(s) => quote_mysql_literal(s),
        Value::Bytes(b) => {
            let mut hex = String::with_capacity(b.len() * 2 + 3);
            hex.push_str("X'");
            for byte in b {
                let _ = write!(hex, "{byte:02x}");
            }
            hex.push('\'');
            hex
        }
        Value::Json(j) => quote_mysql_literal(&j.to_string()),
    }
}

pub(crate) fn build_batch_insert_text_sql_in(
    engine: EngineKind,
    schema: Option<&str>,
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
    let target = quote_qualified(engine, schema, table);
    let cols: Vec<String> = columns.iter().map(|c| quote_ident(engine, c)).collect();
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
            sql.push_str(&value_to_mysql_literal(val));
        }
        sql.push(')');
    }
    Ok(sql)
}

#[allow(clippy::too_many_arguments)]
async fn exec_import_rows(
    flavor: MySqlFlavor,
    engine: EngineKind,
    conn: &mut Conn,
    schema: Option<&str>,
    table: &str,
    columns: &[String],
    prepared_sql: Option<&str>,
    rows: &[ImportedRow],
) -> Result<()> {
    if flavor.uses_prepared_read() {
        let params: Vec<MyValue> = rows
            .iter()
            .flat_map(|r| r.values.iter().map(to_my))
            .collect();
        let sql = prepared_sql.ok_or_else(|| {
            MantaError::Driver("missing prepared SQL template for row import".into())
        })?;
        conn.exec_drop(sql, Params::Positional(params))
            .await
            .map_err(my_err)
    } else {
        let row_slices: Vec<&[Value]> = rows.iter().map(|r| r.values.as_slice()).collect();
        let sql = build_batch_insert_text_sql_in(engine, schema, table, columns, &row_slices)?;
        conn.query_drop(sql).await.map_err(my_err)
    }
}

fn schema_object_predicate(db: &str, object: Option<&str>) -> String {
    match object {
        Some(name) => format!(
            "TABLE_SCHEMA = {} AND TABLE_NAME = {}",
            quote_mysql_literal(db),
            quote_mysql_literal(name)
        ),
        None => format!("TABLE_SCHEMA = {}", quote_mysql_literal(db)),
    }
}

pub(crate) fn tables_schema_sql(db: &str, object: Option<&str>) -> String {
    format!(
        "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES \
         WHERE {} ORDER BY TABLE_NAME",
        schema_object_predicate(db, object)
    )
}

pub(crate) fn columns_schema_sql(db: &str, object: Option<&str>) -> String {
    format!(
        "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY, COLUMN_DEFAULT, EXTRA, DATA_TYPE \
         FROM information_schema.COLUMNS \
         WHERE {} ORDER BY TABLE_NAME, ORDINAL_POSITION",
        schema_object_predicate(db, object)
    )
}

pub(crate) fn indexes_schema_sql(db: &str, object: Option<&str>) -> String {
    format!(
        "SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, COLUMN_NAME \
         FROM information_schema.STATISTICS \
         WHERE {} ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX",
        schema_object_predicate(db, object)
    )
}

pub(crate) fn view_exists_sql(db: &str, name: &str) -> String {
    format!(
        "SELECT 1 FROM information_schema.VIEWS WHERE {}",
        schema_object_predicate(db, Some(name))
    )
}

fn is_missing_metadata_error(e: &mysql_async::Error) -> bool {
    matches!(
        server_code(e),
        Some(ER_UNKNOWN_TABLE | ER_NO_SUCH_TABLE | ER_BAD_FIELD_ERROR)
    )
}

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
    from_my_with_meta(v, col.column_type(), col.character_set(), col.flags())
}

fn from_my_with_meta(
    v: &MyValue,
    ty: ColumnType,
    character_set: u16,
    flags: ColumnFlags,
) -> Value {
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
            ) && (character_set == BINARY_CHARSET
                || flags.contains(ColumnFlags::BINARY_FLAG) && character_set == BINARY_CHARSET)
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
            } else if matches!(
                ty,
                ColumnType::MYSQL_TYPE_TINY
                    | ColumnType::MYSQL_TYPE_SHORT
                    | ColumnType::MYSQL_TYPE_INT24
                    | ColumnType::MYSQL_TYPE_LONG
                    | ColumnType::MYSQL_TYPE_LONGLONG
                    | ColumnType::MYSQL_TYPE_YEAR
            ) {
                std::str::from_utf8(b)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                    .map(Value::Int)
                    .unwrap_or_else(|| Value::Text(String::from_utf8_lossy(b).into_owned()))
            } else if matches!(
                ty,
                ColumnType::MYSQL_TYPE_FLOAT | ColumnType::MYSQL_TYPE_DOUBLE
            ) {
                std::str::from_utf8(b)
                    .ok()
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|f| f.is_finite())
                    .map(Value::Float)
                    .unwrap_or_else(|| Value::Text(String::from_utf8_lossy(b).into_owned()))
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
    flavor: MySqlFlavor,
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
    /// `cfg.engine` (`MySql`, `MariaDb`, `Doris`, or `StarRocks`) is reported by [`DriverAdapter::engine`].
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let flavor = MySqlFlavor::from_engine(cfg.engine)?;
        let host = default_host_for_cfg(cfg);
        let port = default_port_for_cfg(cfg);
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
            .pool_opts(pool_opts_for_flavor(flavor));
        if cfg.tls.enabled {
            let tunnel_host = tunnel.is_some().then_some(host.as_str());
            builder = builder.ssl_opts(build_ssl_opts(cfg, secrets, tunnel_host)?);
        }
        let opts = Opts::from(builder);
        let driver = Self {
            engine: cfg.engine,
            flavor,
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

    /// Runs `queries` (each with an optional row limit) inside one read-only session.
    async fn read_only(
        &self,
        database: &str,
        queries: &[(String, Option<usize>)],
    ) -> Result<Vec<QueryResult>> {
        for (sql, _) in queries {
            validate_read_query(self.flavor, self.engine, sql)?;
        }
        let (mut conn, mut exec) = self.acquire(database).await?;
        // The guard is disarmed however the body ends: only a dropped future may cancel.
        let body: Result<Vec<QueryResult>> = async {
            enter_read_only(self.flavor, &mut conn).await?;
            let mut out = Vec::new();
            for (sql, limit) in queries {
                out.push(run_read_query(self.flavor, &mut conn, &self.opts, sql, *limit).await?);
            }
            Ok(out)
        }
        .await;
        exec.finish();
        let (out, failure) = match body {
            Ok(out) => (out, None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let restored = leave_read_only(self.flavor, conn, failure.is_none()).await;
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

/// Makes the session read-only and opens a read-only transaction on engines that support it.
/// Session-level read-only is what makes MySQL/MariaDB refuse DDL too: DDL implicitly commits
/// and would otherwise run outside the READ ONLY transaction.
async fn enter_read_only(flavor: MySqlFlavor, conn: &mut Conn) -> Result<()> {
    if !flavor.supports_transactions() {
        return Ok(());
    }
    conn.query_drop("SET SESSION TRANSACTION READ ONLY")
        .await
        .map_err(my_err)?;
    conn.query_drop("START TRANSACTION READ ONLY")
        .await
        .map_err(my_err)
}

/// Undoes `enter_read_only`. On failure the connection is disconnected: never hand one with
/// unknown tx/session state or unread packets back to the pool.
async fn leave_read_only(
    flavor: MySqlFlavor,
    mut conn: Conn,
    clean: bool,
) -> std::result::Result<(), mysql_async::Error> {
    if !flavor.supports_transactions() {
        if !clean {
            let _ = conn.disconnect().await;
        }
        return Ok(());
    }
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

async fn collect_stream_result<P: Protocol>(
    opts: &Opts,
    conn_id: u32,
    mut result: mysql_async::QueryResult<'_, '_, P>,
    batch: usize,
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
) -> Result<u64> {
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
    Ok(sent)
}

/// Streams one statement on a connection inside the read path: the columns first, then the rows
/// in chunks of `batch`. Returns the rows sent; a vanished receiver ends the stream early (the
/// server-side query is killed) with `Ok`.
async fn run_stream_query(
    flavor: MySqlFlavor,
    conn: &mut Conn,
    opts: &Opts,
    sql: &str,
    batch: usize,
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
) -> Result<u64> {
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let conn_id = conn.id();
    if flavor.uses_prepared_read() {
        let stmt = conn.prep(sql).await.map_err(my_err)?;
        let out = async {
            let result = conn.exec_iter(&stmt, ()).await.map_err(my_err)?;
            collect_stream_result(opts, conn_id, result, batch, tx).await
        }
        .await;
        let closed = conn.close(stmt).await;
        let sent = out?;
        closed.map_err(my_err)?;
        Ok(sent)
    } else {
        let result = conn.query_iter(sql).await.map_err(my_err)?;
        collect_stream_result::<TextProtocol>(opts, conn_id, result, batch, tx).await
    }
}

async fn collect_query_result<P: Protocol>(
    opts: &Opts,
    conn_id: u32,
    mut result: mysql_async::QueryResult<'_, '_, P>,
    limit: Option<usize>,
    start: Instant,
) -> Result<QueryResult> {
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

/// Runs one read statement (prepared for MySQL/MariaDB, text protocol for Doris/StarRocks).
/// When `limit` cuts the result short, the server-side query is killed (from a second
/// connection) instead of draining the unread rows.
async fn run_read_query(
    flavor: MySqlFlavor,
    conn: &mut Conn,
    opts: &Opts,
    sql: &str,
    limit: Option<usize>,
) -> Result<QueryResult> {
    let start = Instant::now();
    let sql = sql.trim().trim_end_matches(';').trim_end();
    let conn_id = conn.id();
    if flavor.uses_prepared_read() {
        let stmt = conn.prep(sql).await.map_err(my_err)?;
        let out = async {
            let result = conn.exec_iter(&stmt, ()).await.map_err(my_err)?;
            collect_query_result(opts, conn_id, result, limit, start).await
        }
        .await;
        match out {
            Ok(qr) => {
                conn.close(stmt).await.map_err(my_err)?;
                Ok(qr)
            }
            Err(e) => {
                let _ = conn.close(stmt).await;
                Err(e)
            }
        }
    } else {
        let result = conn.query_iter(sql).await.map_err(my_err)?;
        collect_query_result::<TextProtocol>(opts, conn_id, result, limit, start).await
    }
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
            | "largeint"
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
    flavor: MySqlFlavor,
    raw: Option<&str>,
    data_type: &str,
    extra: &str,
) -> Option<String> {
    let raw = raw?;
    match flavor {
        MySqlFlavor::MariaDb => {
            return if raw.eq_ignore_ascii_case("NULL") {
                None
            } else {
                Some(raw.to_string())
            };
        }
        MySqlFlavor::MySql | MySqlFlavor::Doris | MySqlFlavor::StarRocks => {}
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
        self.flavor.capabilities()
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let mut conn = self.pool.get_conn().await.map_err(my_err)?;
        let rows: Vec<Row> = conn
            .query("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME")
            .await
            .map_err(my_err)?;
        Ok(filter_databases(
            self.flavor,
            rows.iter().map(|r| text(r, 0)).collect(),
        ))
    }

    async fn list_routines(&self, database: &str) -> Result<Vec<RoutineInfo>> {
        if !self.flavor.supports_routines() {
            return Ok(Vec::new());
        }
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
        if self.flavor.supports_sequences() {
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
        let (mut conn, mut guard) = self.acquire(database).await?;
        let out: Result<Option<String>> = async {
            let exists: Option<Row> = if self.flavor.uses_prepared_read() {
                conn.exec_first(
                    "SELECT 1 FROM information_schema.VIEWS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
                    (&db, name),
                )
                .await
                .map_err(my_err)?
            } else {
                conn.query_first(view_exists_sql(&db, name))
                    .await
                    .map_err(my_err)?
            };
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
        .await;
        guard.finish();
        out
    }

    async fn routine_definition(
        &self,
        database: &str,
        routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        if !self.flavor.supports_routines() {
            return Ok(None);
        }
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
            RoutineKind::Sequence if self.flavor.supports_sequences() => (
                "SELECT 1 FROM information_schema.TABLES \
                 WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND TABLE_TYPE = 'SEQUENCE'",
                "SEQUENCE",
                "Create Table",
                None,
            ),
            _ => return Ok(None),
        };
        let (mut conn, mut guard) = self.acquire(database).await?;
        let out: Result<Option<RoutineDefinition>> = async {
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
        .await;
        guard.finish();
        out
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let db = self
            .effective_db(database)
            .ok_or_else(|| MantaError::Driver("no database selected".into()))?
            .to_string();
        let mut conn = self.pool.get_conn().await.map_err(my_err)?;
        let tables: Vec<Row> = if self.flavor.uses_prepared_read() {
            conn.exec(
                "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES \
                 WHERE TABLE_SCHEMA = ? AND (? IS NULL OR TABLE_NAME = ?) ORDER BY TABLE_NAME",
                (db.as_str(), object, object),
            )
            .await
            .map_err(my_err)?
        } else {
            conn.query(tables_schema_sql(&db, object))
                .await
                .map_err(my_err)?
        };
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
        let cols: Vec<Row> = if self.flavor.uses_prepared_read() {
            conn.exec(
                "SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY, COLUMN_DEFAULT, EXTRA, DATA_TYPE \
                 FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = ? AND (? IS NULL OR TABLE_NAME = ?) \
                 ORDER BY TABLE_NAME, ORDINAL_POSITION",
                (db.as_str(), object, object),
            )
            .await
            .map_err(my_err)?
        } else {
            conn.query(columns_schema_sql(&db, object))
                .await
                .map_err(my_err)?
        };
        for r in &cols {
            let Some(i) = slot(&text(r, 0)) else {
                continue;
            };
            let raw_default = r.get::<Option<String>, _>(5).flatten();
            let extra = text(r, 6);
            let extra_lower = extra.to_ascii_lowercase();
            let bare_type = text(r, 7);
            let column_type = {
                let ct = text(r, 2);
                if ct.is_empty() { bare_type.clone() } else { ct }
            };
            let enum_values = parse_mysql_enum_values(&column_type);
            objects[i].columns.push(ColumnInfo {
                name: text(r, 1),
                data_type: column_type,
                nullable: text(r, 3) == "YES",
                is_primary_key: text(r, 4) == "PRI",
                default_value: normalize_mysql_default(
                    self.flavor,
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
        let idx: Vec<Row> = if self.flavor.uses_prepared_read() {
            conn.exec(
                "SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, COLUMN_NAME FROM information_schema.STATISTICS \
                 WHERE TABLE_SCHEMA = ? AND (? IS NULL OR TABLE_NAME = ?) \
                 ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX",
                (db.as_str(), object, object),
            )
            .await
            .map_err(my_err)?
        } else {
            match conn.query(indexes_schema_sql(&db, object)).await {
                Ok(rows) => rows,
                Err(e) if is_missing_metadata_error(&e) => Vec::new(),
                Err(e) => return Err(my_err(e)),
            }
        };
        for r in &idx {
            let Some(i) = slot(&text(r, 0)) else {
                continue;
            };
            let iname = text(r, 1);
            let col_name = text(r, 3);
            if iname.is_empty() || col_name.is_empty() {
                continue;
            }
            let indexes = &mut objects[i].indexes;
            if indexes.last().is_none_or(|i| i.name != iname) {
                indexes.push(IndexInfo {
                    is_unique: r.get::<i64, _>(2).unwrap_or(1) == 0,
                    is_primary: iname == "PRIMARY",
                    name: iname,
                    columns: Vec::new(),
                    constraint_name: None,
                    is_immutable: false,
                    ..Default::default()
                });
            }
            indexes.last_mut().expect("pushed").columns.push(col_name);
        }
        if self.flavor.supports_foreign_keys() {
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
        }
        Ok(SchemaSummary {
            database: db,
            objects,
        })
    }

    async fn referencing_keys(&self, database: &str, object: &str) -> Result<Vec<ReferencingKey>> {
        if !self.flavor.supports_foreign_keys() {
            return Ok(Vec::new());
        }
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
            } => build_select_sql_in(
                self.engine,
                self.effective_db(database),
                &object,
                filter.as_deref(),
                &sort,
            ),
        };
        validate_read_query(self.flavor, self.engine, &sql)?;
        let (mut conn, mut exec) = self.acquire(database).await?;
        // Same lifecycle as `read_only`; the guard is disarmed however the body ends.
        let streamed = match enter_read_only(self.flavor, &mut conn).await {
            Ok(()) => run_stream_query(self.flavor, &mut conn, &self.opts, &sql, batch, &tx).await,
            Err(e) => Err(e),
        };
        exec.finish();
        let restored = leave_read_only(self.flavor, conn, streamed.is_ok()).await;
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
        validate_read_query(self.flavor, self.engine, query)?;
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
                if self.flavor.supports_transactions() {
                    let _ = conn.query_drop("ROLLBACK").await;
                }
                if !self.flavor.resets_connection() || !self.flavor.supports_transactions() {
                    let _ = conn.disconnect().await;
                }
                return Err(e);
            }
        };
        if !self.flavor.supports_transactions() {
            if !self.flavor.resets_connection() {
                let _ = conn.disconnect().await;
            }
            return Ok(QueryResult {
                rows_affected,
                execution_time_ms: start.elapsed().as_millis() as u64,
                ..Default::default()
            });
        }
        // Changing transaction characteristics is an error exactly while a transaction is open
        // (MySQL and MariaDB alike); READ WRITE is the default, so the idle case is a no-op.
        let out = match conn.query_drop("SET TRANSACTION READ WRITE").await {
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
        };
        if !self.flavor.resets_connection() {
            let _ = conn.disconnect().await;
        }
        out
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
        let supports_tx = self.flavor.supports_transactions();
        let use_tx = wrap_tx && supports_tx;
        let (mut conn, mut exec) = self.acquire(database).await?;
        let start = Instant::now();

        let out: Result<ScriptRunResult> = async {
            if use_tx {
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
                        if supports_tx {
                            let _ = conn.query_drop("ROLLBACK").await;
                        }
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
                                if supports_tx {
                                    let _ = conn.query_drop("ROLLBACK").await;
                                }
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
                        if supports_tx {
                            let _ = conn.query_drop("ROLLBACK").await;
                        }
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
                            if supports_tx {
                                let _ = conn.query_drop("ROLLBACK").await;
                            }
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

            if use_tx {
                if let Err(e) = conn.query_drop("COMMIT").await {
                    let _ = conn.query_drop("ROLLBACK").await;
                    return Err(my_err(e));
                }
            } else if supports_tx {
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
        if !self.flavor.capabilities().supports_inline_edit {
            return Err(MantaError::Unsupported(format!(
                "{} does not support inline cell editing; use the Query editor instead",
                self.engine.spec().label
            )));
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
        if !self.flavor.supports_transactions() {
            return Err(MantaError::Unsupported(format!(
                "{} does not support transactional row mutations; use the Query editor instead",
                self.engine.spec().label
            )));
        }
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
        let supports_tx = self.flavor.supports_transactions();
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
        let (mut conn, mut exec) = self.acquire(database).await?;
        let schema = self.effective_db(database).map(str::to_string);
        let cap = batch_row_cap(self.engine, plan.columns.len(), 500);
        let single_sql = if self.flavor.uses_prepared_read() {
            Some(build_batch_insert_sql_in(
                self.engine,
                schema.as_deref(),
                &plan.target_table,
                &plan.columns,
                1,
            )?)
        } else {
            None
        };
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
                            let batch_sql = if self.flavor.uses_prepared_read() {
                                Some(build_batch_insert_sql_in(
                                    self.engine,
                                    schema.as_deref(),
                                    &plan.target_table,
                                    &plan.columns,
                                    slice.len(),
                                )?)
                            } else {
                                None
                            };
                            match exec_import_rows(
                                self.flavor,
                                self.engine,
                                &mut conn,
                                schema.as_deref(),
                                &plan.target_table,
                                &plan.columns,
                                batch_sql.as_deref(),
                                slice,
                            )
                            .await
                            {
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
                                                error: batch_err.to_string(),
                                            };
                                            if supports_tx
                                                && conn
                                                    .query_drop("SAVEPOINT manta_imp_probe")
                                                    .await
                                                    .is_ok()
                                            {
                                                for row in slice {
                                                    if let Err(e) = exec_import_rows(
                                                        self.flavor,
                                                        self.engine,
                                                        &mut conn,
                                                        schema.as_deref(),
                                                        &plan.target_table,
                                                        &plan.columns,
                                                        single_sql.as_deref(),
                                                        std::slice::from_ref(row),
                                                    )
                                                    .await
                                                    {
                                                        fatal = FailedRow {
                                                            row_number: row.row_number,
                                                            error: e.to_string(),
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
                                                rolled_back: supports_tx,
                                                fatal_error: Some(fatal),
                                            });
                                        }
                                        RowErrorPolicy::StopKeep => {
                                            let mut batch_ok = 0u64;
                                            let mut last_rn = 0u64;
                                            for row in slice {
                                                match exec_import_rows(
                                                    self.flavor,
                                                    self.engine,
                                                    &mut conn,
                                                    schema.as_deref(),
                                                    &plan.target_table,
                                                    &plan.columns,
                                                    single_sql.as_deref(),
                                                    std::slice::from_ref(row),
                                                )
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
                                                    conn.query_drop("SAVEPOINT manta_imp_row")
                                                        .await
                                                        .map_err(my_err)?;
                                                }
                                                match exec_import_rows(
                                                    self.flavor,
                                                    self.engine,
                                                    &mut conn,
                                                    schema.as_deref(),
                                                    &plan.target_table,
                                                    &plan.columns,
                                                    single_sql.as_deref(),
                                                    std::slice::from_ref(row),
                                                )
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
        if out.is_err() || !self.flavor.resets_connection() {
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
        let supports_tx = self.flavor.supports_transactions();
        if single_transaction && !supports_tx {
            return Err(MantaError::Unsupported(format!(
                "{} does not support single-transaction SQL import",
                self.engine.spec().label
            )));
        }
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
                        if supports_tx {
                            let _ = conn.query_drop("ROLLBACK").await;
                        }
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
                                    if supports_tx {
                                        let _ = conn.query_drop("ROLLBACK").await;
                                    }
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
                                        if supports_tx {
                                            let _ = conn.query_drop("ROLLBACK").await;
                                        }
                                        return Err(MantaError::Cancelled);
                                    }
                                } else {
                                    if supports_tx {
                                        let _ = conn.query_drop("ROLLBACK").await;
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
            normalize_mysql_default(MySqlFlavor::MySql, Some("O'Brien"), "varchar(64)", ""),
            Some("'O''Brien'".to_string())
        );
        assert_eq!(
            normalize_mysql_default(MySqlFlavor::MySql, Some(""), "varchar(64)", ""),
            Some("''".to_string())
        );
        assert_eq!(
            normalize_mysql_default(MySqlFlavor::MySql, Some("42"), "int", ""),
            Some("42".to_string())
        );
        assert_eq!(
            normalize_mysql_default(MySqlFlavor::Doris, Some("123"), "largeint", ""),
            Some("123".to_string())
        );
        assert_eq!(
            normalize_mysql_default(
                MySqlFlavor::MySql,
                Some("uuid()"),
                "varchar(36)",
                "DEFAULT_GENERATED"
            ),
            Some("(uuid())".to_string())
        );
        assert_eq!(
            normalize_mysql_default(
                MySqlFlavor::MySql,
                Some("CURRENT_TIMESTAMP"),
                "timestamp",
                "DEFAULT_GENERATED"
            ),
            Some("CURRENT_TIMESTAMP".to_string())
        );
        assert_eq!(
            normalize_mysql_default(MySqlFlavor::MariaDb, Some("'anon'"), "varchar(64)", ""),
            Some("'anon'".to_string())
        );
        assert_eq!(
            normalize_mysql_default(MySqlFlavor::MariaDb, Some("NULL"), "varchar(64)", ""),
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

    #[test]
    fn olap_mysql_flavor_filters_internal_databases_and_reports_honest_capabilities() {
        let raw_dbs = vec![
            "__internal_schema".to_string(),
            "_statistics_".to_string(),
            "analytics".to_string(),
            "information_schema".to_string(),
            "INFORMATION_SCHEMA".to_string(),
            "mysql".to_string(),
            "performance_schema".to_string(),
            "prod_olap".to_string(),
            "sys".to_string(),
        ];
        for flavor in [MySqlFlavor::Doris, MySqlFlavor::StarRocks] {
            assert_eq!(
                filter_databases(flavor, raw_dbs.clone()),
                vec!["analytics".to_string(), "prod_olap".to_string()],
                "flavor={flavor:?}"
            );
            let caps = flavor.capabilities();
            assert_eq!(caps.data_model, DataModel::Tabular);
            assert!(!caps.supports_schemas);
            assert!(!caps.supports_transactions);
            assert!(caps.supports_explain);
            assert!(caps.supports_cancel);
            assert!(!caps.supports_inline_edit);
            assert!(caps.supports_pagination);
        }

        for flavor in [MySqlFlavor::MySql, MySqlFlavor::MariaDb] {
            assert_eq!(filter_databases(flavor, raw_dbs.clone()), raw_dbs);
            let caps = flavor.capabilities();
            assert!(caps.supports_transactions);
            assert!(caps.supports_inline_edit);
            assert!(caps.supports_cancel);
        }
    }

    #[test]
    fn olap_mysql_flavor_pool_opts_and_connection_defaults() {
        use manta_core::connection::EnvTag;

        assert_eq!(
            MySqlFlavor::from_engine(EngineKind::MySql).unwrap(),
            MySqlFlavor::MySql
        );
        assert_eq!(
            MySqlFlavor::from_engine(EngineKind::MariaDb).unwrap(),
            MySqlFlavor::MariaDb
        );
        #[cfg(feature = "doris")]
        assert_eq!(
            MySqlFlavor::from_engine(EngineKind::Doris).unwrap(),
            MySqlFlavor::Doris
        );
        #[cfg(not(feature = "doris"))]
        assert!(matches!(
            MySqlFlavor::from_engine(EngineKind::Doris),
            Err(MantaError::Unsupported(_))
        ));
        #[cfg(feature = "starrocks")]
        assert_eq!(
            MySqlFlavor::from_engine(EngineKind::StarRocks).unwrap(),
            MySqlFlavor::StarRocks
        );
        #[cfg(not(feature = "starrocks"))]
        assert!(matches!(
            MySqlFlavor::from_engine(EngineKind::StarRocks),
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            MySqlFlavor::from_engine(EngineKind::Postgres),
            Err(MantaError::Unsupported(_))
        ));

        assert!(!pool_opts_for_flavor(MySqlFlavor::Doris).reset_connection());
        assert!(!pool_opts_for_flavor(MySqlFlavor::StarRocks).reset_connection());
        assert!(pool_opts_for_flavor(MySqlFlavor::MySql).reset_connection());
        assert!(pool_opts_for_flavor(MySqlFlavor::MariaDb).reset_connection());

        let doris_cfg = ConnectionConfig::new("doris", EngineKind::Doris, EnvTag::Local);
        assert_eq!(default_port_for_cfg(&doris_cfg), 9030);
        assert_eq!(default_host_for_cfg(&doris_cfg), "127.0.0.1");

        let mut sr_cfg = ConnectionConfig::new("sr", EngineKind::StarRocks, EnvTag::Local);
        assert_eq!(default_port_for_cfg(&sr_cfg), 9030);
        sr_cfg.port = Some(9130);
        assert_eq!(default_port_for_cfg(&sr_cfg), 9130);

        let my_cfg = ConnectionConfig::new("my", EngineKind::MySql, EnvTag::Local);
        assert_eq!(default_port_for_cfg(&my_cfg), 3306);
        assert_eq!(default_host_for_cfg(&my_cfg), "localhost");
    }

    #[test]
    fn olap_mysql_flavor_schema_introspection_sql_builders() {
        let tables_all = tables_schema_sql("analytics", None);
        assert!(tables_all.contains("information_schema.TABLES"));
        assert!(tables_all.contains("TABLE_SCHEMA = 'analytics'"));
        assert!(!tables_all.contains("TABLE_NAME ="));

        let tables_one = tables_schema_sql("app'db", Some("ev\\ents"));
        assert!(tables_one.contains("TABLE_SCHEMA = 'app''db'"));
        assert!(tables_one.contains("TABLE_NAME = 'ev\\\\ents'"));

        let cols = columns_schema_sql("analytics", Some("orders"));
        assert!(cols.contains("information_schema.COLUMNS"));
        assert!(!cols.contains("GENERATION_EXPRESSION"));
        assert!(!cols.contains("SRS_ID"));
        assert!(!cols.contains("CHECK_CONSTRAINTS"));
        assert!(!cols.contains("KEY_COLUMN_USAGE"));

        let idx = indexes_schema_sql("analytics", None);
        assert!(idx.contains("information_schema.STATISTICS"));
        assert!(!idx.contains("KEY_COLUMN_USAGE"));

        for flavor in [MySqlFlavor::Doris, MySqlFlavor::StarRocks] {
            assert!(!flavor.supports_foreign_keys());
            assert!(!flavor.supports_routines());
            assert!(!flavor.supports_sequences());
            assert!(!flavor.uses_prepared_read());
            assert!(flavor.enforces_classifier_on_read());
        }
        assert!(MySqlFlavor::MariaDb.supports_sequences());
        assert!(!MySqlFlavor::MySql.supports_sequences());
    }

    #[tokio::test]
    async fn olap_mysql_flavor_read_query_validation_and_write_guards() {
        for (engine, flavor) in [
            (EngineKind::Doris, MySqlFlavor::Doris),
            (EngineKind::StarRocks, MySqlFlavor::StarRocks),
        ] {
            for ok_sql in [
                "SELECT 1",
                "WITH cte AS (SELECT 1 AS x) SELECT * FROM cte",
                "SHOW DATABASES",
                "SHOW TABLES",
                "DESCRIBE `events`",
                "EXPLAIN SELECT * FROM `events`",
            ] {
                assert!(
                    validate_read_query(flavor, engine, ok_sql).is_ok(),
                    "{engine:?} should allow {ok_sql}"
                );
            }

            for bad_sql in [
                "INSERT INTO t VALUES (1)",
                "DROP TABLE t",
                "SELECT 1; SELECT 2",
                "SELECT 1; DROP TABLE t",
                "SELECT 1 INTO OUTFILE '/tmp/leak.csv'",
                "SELECT * FROM s3('s3://bucket/key')",
                "SELECT * FROM hdfs('hdfs://nn/path')",
                "SELECT broker_load('job')",
                "EXPORT TABLE db.tbl TO 's3://b/k'",
                "SET SESSION foo = 1",
                "",
                "-- comment only",
            ] {
                assert!(
                    matches!(
                        validate_read_query(flavor, engine, bad_sql),
                        Err(MantaError::QueryRejected(_))
                    ),
                    "{engine:?} should reject {bad_sql}"
                );
            }

            let opts = Opts::default();
            let driver = MySqlDriver {
                engine,
                flavor,
                pool: Pool::new(opts.clone()),
                opts,
                default_db: Some("analytics".into()),
                execs: Arc::default(),
                tunnel: Mutex::new(None),
            };

            assert!(matches!(
                driver
                    .execute_read("analytics", "SELECT 1; SELECT 2", None)
                    .await,
                Err(MantaError::QueryRejected(_))
            ));
            assert!(matches!(
                driver
                    .execute_read("analytics", "SELECT * FROM s3('s3://b/k')", None)
                    .await,
                Err(MantaError::QueryRejected(_))
            ));

            let (tx, _rx) = tokio::sync::mpsc::channel(4);
            assert!(matches!(
                driver
                    .stream_read(
                        "analytics",
                        ReadSource::Query("SELECT 1 INTO OUTFILE '/tmp/x'".into()),
                        10,
                        tx.clone(),
                    )
                    .await,
                Err(MantaError::QueryRejected(_))
            ));
            assert!(matches!(
                driver
                    .stream_read(
                        "analytics",
                        ReadSource::Object {
                            object: "events".into(),
                            filter: Some("1=1); DROP TABLE events; --".into()),
                            sort: vec![],
                        },
                        10,
                        tx,
                    )
                    .await,
                Err(MantaError::QueryRejected(_))
            ));

            assert!(matches!(
                driver.apply_edits("analytics", "events", &[]).await,
                Err(MantaError::Unsupported(_))
            ));
            assert!(matches!(
                driver.apply_mutations("analytics", "events", &[]).await,
                Err(MantaError::Unsupported(_))
            ));
            assert!(
                driver
                    .list_routines("analytics")
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                driver
                    .referencing_keys("analytics", "events")
                    .await
                    .unwrap()
                    .is_empty()
            );
            let routine = RoutineInfo {
                kind: RoutineKind::Function,
                schema: Some("analytics".into()),
                name: "my_udf".into(),
                signature: None,
                table: None,
            };
            assert!(
                driver
                    .routine_definition("analytics", &routine)
                    .await
                    .unwrap()
                    .is_none()
            );

            let (imp_tx, imp_rx) = tokio::sync::mpsc::channel(1);
            drop(imp_tx);
            let (prog_tx, _prog_rx) = tokio::sync::mpsc::channel(1);
            let rollback_plan = RowImportPlan {
                create_table_sql: None,
                target_table: "events".into(),
                columns: vec!["id".into()],
                single_transaction: false,
                on_error: RowErrorPolicy::Rollback,
            };
            assert!(matches!(
                driver
                    .import_rows("analytics", rollback_plan, imp_rx, prog_tx)
                    .await,
                Err(MantaError::Unsupported(_))
            ));
        }
    }

    #[test]
    fn olap_mysql_value_to_mysql_literal_and_batch_insert_text_sql() {
        assert_eq!(value_to_mysql_literal(&Value::Null), "NULL");
        assert_eq!(value_to_mysql_literal(&Value::Bool(true)), "1");
        assert_eq!(value_to_mysql_literal(&Value::Bool(false)), "0");
        assert_eq!(value_to_mysql_literal(&Value::Int(-42)), "-42");
        assert_eq!(value_to_mysql_literal(&Value::Float(3.5)), "3.5");
        assert_eq!(value_to_mysql_literal(&Value::Float(f64::NAN)), "NULL");
        assert_eq!(
            value_to_mysql_literal(&Value::Float(f64::INFINITY)),
            "NULL"
        );
        assert_eq!(
            value_to_mysql_literal(&Value::Text("a'b\\c\0d\ne\rf\x1ag".into())),
            "'a''b\\\\c\\0d\\ne\\rf\\Zg'"
        );
        assert_eq!(
            value_to_mysql_literal(&Value::Bytes(vec![0x01, 0xab, 0xff])),
            "X'01abff'"
        );
        assert_eq!(value_to_mysql_literal(&Value::Bytes(vec![])), "X''");
        assert_eq!(
            value_to_mysql_literal(&Value::Json(serde_json::json!({"k": "v'1"}))),
            "'{\"k\":\"v''1\"}'"
        );

        let cols = vec!["id".into(), "note".into(), "raw".into()];
        let r1 = [
            Value::Int(1),
            Value::Text("O'Brien".into()),
            Value::Bytes(vec![0xde, 0xad]),
        ];
        let r2 = [Value::Int(2), Value::Null, Value::Bool(true)];
        let sql = build_batch_insert_text_sql_in(
            EngineKind::Doris,
            Some("analytics"),
            "events",
            &cols,
            &[&r1, &r2],
        )
        .unwrap();
        assert_eq!(
            sql,
            "INSERT INTO `analytics`.`events` (`id`, `note`, `raw`) VALUES (1, 'O''Brien', X'dead'), (2, NULL, 1)"
        );
    }

    #[test]
    fn olap_mysql_text_protocol_from_my_value_mapping() {
        let empty = ColumnFlags::empty();
        assert_eq!(
            from_my_with_meta(
                &MyValue::Bytes(b"42".to_vec()),
                ColumnType::MYSQL_TYPE_LONGLONG,
                33,
                empty
            ),
            Value::Int(42)
        );
        // Doris LARGEINT (> i64::MAX) falls back cleanly to Text without precision loss.
        assert_eq!(
            from_my_with_meta(
                &MyValue::Bytes(b"170141183460469231731687303715884105727".to_vec()),
                ColumnType::MYSQL_TYPE_LONGLONG,
                33,
                empty
            ),
            Value::Text("170141183460469231731687303715884105727".into())
        );
        assert_eq!(
            from_my_with_meta(
                &MyValue::Bytes(b"3.25".to_vec()),
                ColumnType::MYSQL_TYPE_DOUBLE,
                33,
                empty
            ),
            Value::Float(3.25)
        );
        assert_eq!(
            from_my_with_meta(
                &MyValue::Bytes(b"1.50".to_vec()),
                ColumnType::MYSQL_TYPE_NEWDECIMAL,
                33,
                empty
            ),
            Value::Text("1.50".into())
        );
        assert_eq!(
            from_my_with_meta(
                &MyValue::Bytes(br#"{"k":1}"#.to_vec()),
                ColumnType::MYSQL_TYPE_JSON,
                33,
                empty
            ),
            Value::Json(serde_json::json!({"k": 1}))
        );
        assert_eq!(
            from_my_with_meta(
                &MyValue::Bytes(b"\x01\x02".to_vec()),
                ColumnType::MYSQL_TYPE_BLOB,
                BINARY_CHARSET,
                empty
            ),
            Value::Bytes(vec![1, 2])
        );
    }

    #[cfg(any(feature = "doris", feature = "starrocks"))]
    mod mock_olap_fe {
        use super::*;

        fn write_lenenc_int(out: &mut Vec<u8>, v: u64) {
            if v < 251 {
                out.push(v as u8);
            } else if v < 1 << 16 {
                out.push(0xfc);
                out.extend_from_slice(&(v as u16).to_le_bytes());
            } else {
                out.push(0xfd);
                out.extend_from_slice(&(v as u32).to_le_bytes()[..3]);
            }
        }

        fn write_lenenc_str(out: &mut Vec<u8>, s: &[u8]) {
            write_lenenc_int(out, s.len() as u64);
            out.extend_from_slice(s);
        }

        async fn send_mysql_packet<S: tokio::io::AsyncWrite + Unpin>(
            stream: &mut S,
            seq: u8,
            payload: &[u8],
        ) -> std::io::Result<()> {
            use tokio::io::AsyncWriteExt;
            let len = payload.len() as u32;
            let hdr = [
                (len & 0xff) as u8,
                ((len >> 8) & 0xff) as u8,
                ((len >> 16) & 0xff) as u8,
                seq,
            ];
            stream.write_all(&hdr).await?;
            stream.write_all(payload).await?;
            stream.flush().await
        }

        async fn read_mysql_packet<S: tokio::io::AsyncRead + Unpin>(
            stream: &mut S,
        ) -> std::io::Result<Option<(u8, Vec<u8>)>> {
            use tokio::io::AsyncReadExt;
            let mut hdr = [0u8; 4];
            if let Err(e) = stream.read_exact(&mut hdr).await {
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    return Ok(None);
                }
                return Err(e);
            }
            let len = (hdr[0] as usize) | ((hdr[1] as usize) << 8) | ((hdr[2] as usize) << 16);
            let mut payload = vec![0u8; len];
            stream.read_exact(&mut payload).await?;
            Ok(Some((hdr[3], payload)))
        }

        fn ok_packet(affected: u64) -> Vec<u8> {
            let mut p = vec![0x00];
            write_lenenc_int(&mut p, affected);
            write_lenenc_int(&mut p, 0);
            p.extend_from_slice(&0x0002u16.to_le_bytes()); // SERVER_STATUS_AUTOCOMMIT
            p.extend_from_slice(&0u16.to_le_bytes()); // warnings
            p
        }

        fn eof_ok_packet() -> Vec<u8> {
            let mut p = vec![0xfe];
            write_lenenc_int(&mut p, 0);
            write_lenenc_int(&mut p, 0);
            p.extend_from_slice(&0x0002u16.to_le_bytes());
            p.extend_from_slice(&0u16.to_le_bytes());
            p
        }

        fn err_packet(code: u16, msg: &str) -> Vec<u8> {
            let mut p = vec![0xff];
            p.extend_from_slice(&code.to_le_bytes());
            p.push(b'#');
            p.extend_from_slice(b"42S02");
            p.extend_from_slice(msg.as_bytes());
            p
        }

        fn column_def_packet(name: &str, col_type: ColumnType) -> Vec<u8> {
            let mut p = Vec::new();
            write_lenenc_str(&mut p, b"def");
            write_lenenc_str(&mut p, b"");
            write_lenenc_str(&mut p, b"");
            write_lenenc_str(&mut p, b"");
            write_lenenc_str(&mut p, name.as_bytes());
            write_lenenc_str(&mut p, b"");
            p.push(0x0c); // length of fixed-length fields
            p.extend_from_slice(&33u16.to_le_bytes()); // utf8
            p.extend_from_slice(&255u32.to_le_bytes());
            p.push(col_type as u8);
            p.extend_from_slice(&0u16.to_le_bytes());
            p.push(0u8);
            p.extend_from_slice(&[0, 0]);
            p
        }

        async fn send_text_resultset<S: tokio::io::AsyncWrite + Unpin>(
            stream: &mut S,
            cols: &[(&str, ColumnType)],
            rows: &[Vec<Option<&[u8]>>],
        ) -> std::io::Result<()> {
            let mut seq = 1u8;
            let mut count_pkt = Vec::new();
            write_lenenc_int(&mut count_pkt, cols.len() as u64);
            send_mysql_packet(stream, seq, &count_pkt).await?;
            seq = seq.wrapping_add(1);
            for (name, ty) in cols {
                send_mysql_packet(stream, seq, &column_def_packet(name, *ty)).await?;
                seq = seq.wrapping_add(1);
            }
            for row in rows {
                let mut r = Vec::new();
                for cell in row {
                    match cell {
                        None => r.push(0xfb),
                        Some(bytes) => write_lenenc_str(&mut r, bytes),
                    }
                }
                send_mysql_packet(stream, seq, &r).await?;
                seq = seq.wrapping_add(1);
            }
            send_mysql_packet(stream, seq, &eof_ok_packet()).await
        }

        async fn spawn_mock_olap_fe() -> (
            u16,
            Arc<Mutex<Vec<u8>>>,
            Arc<Mutex<Vec<String>>>,
            tokio::task::JoinHandle<()>,
        ) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let opcodes: Arc<Mutex<Vec<u8>>> = Arc::default();
            let queries: Arc<Mutex<Vec<String>>> = Arc::default();
            let opcodes_bg = opcodes.clone();
            let queries_bg = queries.clone();

            let handle = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    let opcodes = opcodes_bg.clone();
                    let queries = queries_bg.clone();
                    tokio::spawn(async move {
                        let caps: u32 = 0x010b_a20f;
                        let mut greeting = Vec::new();
                        greeting.push(0x0a);
                        greeting.extend_from_slice(b"8.0.32-doris-2.1\0");
                        greeting.extend_from_slice(&42u32.to_le_bytes());
                        greeting.extend_from_slice(b"12345678");
                        greeting.push(0x00);
                        greeting.extend_from_slice(&((caps & 0xffff) as u16).to_le_bytes());
                        greeting.push(33); // utf8
                        greeting.extend_from_slice(&0x0002u16.to_le_bytes());
                        greeting.extend_from_slice(&(((caps >> 16) & 0xffff) as u16).to_le_bytes());
                        greeting.push(21);
                        greeting.extend_from_slice(&[0u8; 10]);
                        greeting.extend_from_slice(b"123456789012\0");
                        greeting.extend_from_slice(b"mysql_native_password\0");

                        if send_mysql_packet(&mut sock, 0, &greeting).await.is_err() {
                            return;
                        }
                        let Ok(Some(_auth)) = read_mysql_packet(&mut sock).await else {
                            return;
                        };
                        if send_mysql_packet(&mut sock, 2, &ok_packet(0)).await.is_err() {
                            return;
                        }

                        while let Ok(Some((_seq, pkt))) = read_mysql_packet(&mut sock).await {
                            let Some(&cmd) = pkt.first() else {
                                break;
                            };
                            opcodes.lock().unwrap().push(cmd);
                            match cmd {
                                0x01 => break, // COM_QUIT
                                0x0e => {
                                    let _ = send_mysql_packet(&mut sock, 1, &ok_packet(0)).await;
                                }
                                0x03 => {
                                    let sql = String::from_utf8_lossy(&pkt[1..]).to_string();
                                    queries.lock().unwrap().push(sql.clone());
                                    let res = if sql.contains("@@max_allowed_packet")
                                        || sql.contains("@@wait_timeout")
                                    {
                                        send_text_resultset(
                                            &mut sock,
                                            &[
                                                (
                                                    "@@max_allowed_packet",
                                                    ColumnType::MYSQL_TYPE_LONGLONG,
                                                ),
                                                ("@@wait_timeout", ColumnType::MYSQL_TYPE_LONGLONG),
                                            ],
                                            &[vec![Some(b"16777216"), Some(b"28800")]],
                                        )
                                        .await
                                    } else if sql == "SELECT 1" {
                                        send_text_resultset(
                                            &mut sock,
                                            &[("1", ColumnType::MYSQL_TYPE_LONGLONG)],
                                            &[vec![Some(b"1")]],
                                        )
                                        .await
                                    } else if sql.starts_with("INSERT ") && sql.contains("'bad'") {
                                        send_mysql_packet(
                                            &mut sock,
                                            1,
                                            &err_packet(1064, "simulated bad row"),
                                        )
                                        .await
                                    } else if sql.starts_with("USE ")
                                        || sql.starts_with("INSERT ")
                                        || sql.starts_with("KILL QUERY ")
                                    {
                                        send_mysql_packet(&mut sock, 1, &ok_packet(3)).await
                                    } else if sql.contains("information_schema.SCHEMATA") {
                                        send_text_resultset(
                                            &mut sock,
                                            &[("SCHEMA_NAME", ColumnType::MYSQL_TYPE_VAR_STRING)],
                                            &[
                                                vec![Some(b"__internal_schema")],
                                                vec![Some(b"_statistics_")],
                                                vec![Some(b"analytics")],
                                                vec![Some(b"information_schema")],
                                                vec![Some(b"mysql")],
                                                vec![Some(b"performance_schema")],
                                                vec![Some(b"sys")],
                                            ],
                                        )
                                        .await
                                    } else if sql.contains("information_schema.TABLES") {
                                        send_text_resultset(
                                            &mut sock,
                                            &[
                                                ("TABLE_NAME", ColumnType::MYSQL_TYPE_VAR_STRING),
                                                ("TABLE_TYPE", ColumnType::MYSQL_TYPE_VAR_STRING),
                                            ],
                                            &[vec![Some(b"events"), Some(b"BASE TABLE")]],
                                        )
                                        .await
                                    } else if sql.contains("information_schema.COLUMNS") {
                                        send_text_resultset(
                                            &mut sock,
                                            &[
                                                ("TABLE_NAME", ColumnType::MYSQL_TYPE_VAR_STRING),
                                                ("COLUMN_NAME", ColumnType::MYSQL_TYPE_VAR_STRING),
                                                ("COLUMN_TYPE", ColumnType::MYSQL_TYPE_VAR_STRING),
                                                ("IS_NULLABLE", ColumnType::MYSQL_TYPE_VAR_STRING),
                                                ("COLUMN_KEY", ColumnType::MYSQL_TYPE_VAR_STRING),
                                                (
                                                    "COLUMN_DEFAULT",
                                                    ColumnType::MYSQL_TYPE_VAR_STRING,
                                                ),
                                                ("EXTRA", ColumnType::MYSQL_TYPE_VAR_STRING),
                                                ("DATA_TYPE", ColumnType::MYSQL_TYPE_VAR_STRING),
                                            ],
                                            &[
                                                vec![
                                                    Some(b"events"),
                                                    Some(b"id"),
                                                    Some(b"bigint(20)"),
                                                    Some(b"NO"),
                                                    Some(b"PRI"),
                                                    None,
                                                    Some(b""),
                                                    Some(b"bigint"),
                                                ],
                                                vec![
                                                    Some(b"events"),
                                                    Some(b"score"),
                                                    Some(b"double"),
                                                    Some(b"YES"),
                                                    Some(b""),
                                                    Some(b"0"),
                                                    Some(b""),
                                                    Some(b"double"),
                                                ],
                                            ],
                                        )
                                        .await
                                    } else if sql.contains("information_schema.VIEWS") {
                                        send_text_resultset(
                                            &mut sock,
                                            &[("1", ColumnType::MYSQL_TYPE_LONGLONG)],
                                            &[vec![Some(b"1")]],
                                        )
                                        .await
                                    } else if sql.starts_with("SHOW CREATE VIEW ") {
                                        send_text_resultset(
                                            &mut sock,
                                            &[
                                                ("View", ColumnType::MYSQL_TYPE_VAR_STRING),
                                                ("Create View", ColumnType::MYSQL_TYPE_VAR_STRING),
                                            ],
                                            &[vec![
                                                Some(b"events_v"),
                                                Some(
                                                    b"CREATE VIEW `events_v` AS SELECT * FROM `events`",
                                                ),
                                            ]],
                                        )
                                        .await
                                    } else if sql.contains("information_schema.STATISTICS") {
                                        send_mysql_packet(
                                            &mut sock,
                                            1,
                                            &err_packet(
                                                ER_NO_SUCH_TABLE,
                                                "Unknown table STATISTICS",
                                            ),
                                        )
                                        .await
                                    } else if sql.starts_with("SELECT COUNT(*)") {
                                        send_text_resultset(
                                            &mut sock,
                                            &[("COUNT(*)", ColumnType::MYSQL_TYPE_LONGLONG)],
                                            &[vec![Some(b"2")]],
                                        )
                                        .await
                                    } else {
                                        send_text_resultset(
                                            &mut sock,
                                            &[
                                                ("id", ColumnType::MYSQL_TYPE_LONGLONG),
                                                ("score", ColumnType::MYSQL_TYPE_DOUBLE),
                                                ("note", ColumnType::MYSQL_TYPE_VAR_STRING),
                                            ],
                                            &[
                                                vec![Some(b"10"), Some(b"3.5"), None],
                                                vec![Some(b"11"), Some(b"7.25"), Some(b"ok")],
                                            ],
                                        )
                                        .await
                                    };
                                    if res.is_err() {
                                        break;
                                    }
                                }
                                other => {
                                    let _ = send_mysql_packet(
                                        &mut sock,
                                        1,
                                        &err_packet(
                                            1295,
                                            &format!("unsupported opcode {other:#x}"),
                                        ),
                                    )
                                    .await;
                                }
                            }
                        }
                    });
                }
            });
            (port, opcodes, queries, handle)
        }

        #[tokio::test]
        async fn olap_mysql_wire_protocol_avoids_reset_prep_and_tx_statements() {
            use manta_core::connection::EnvTag;

            let engines: &[EngineKind] = &[
                #[cfg(feature = "doris")]
                EngineKind::Doris,
                #[cfg(feature = "starrocks")]
                EngineKind::StarRocks,
            ];
            for &engine in engines {
                let (port, opcodes, queries, handle) = spawn_mock_olap_fe().await;
                let mut cfg = ConnectionConfig::new("olap-mock", engine, EnvTag::Local);
                cfg.host = Some("127.0.0.1".into());
                cfg.port = Some(port);
                cfg.username = Some("root".into());
                cfg.default_database = Some("analytics".into());
                let ssh = Arc::new(SshTunnelManager::new(
                    Vec::new(),
                    std::env::temp_dir().join("manta-olap-mysql-test-kh"),
                ));

                let drv = MySqlDriver::connect(&cfg, &ResolvedSecrets::default(), ssh)
                    .await
                    .unwrap();
                assert_eq!(drv.engine(), engine);

                let dbs = drv.list_databases().await.unwrap();
                assert_eq!(dbs, vec!["analytics"]);

                let schema = drv.get_schema("analytics", None).await.unwrap();
                assert_eq!(schema.objects.len(), 1);
                assert_eq!(schema.objects[0].name, "events");
                assert_eq!(schema.objects[0].columns.len(), 2);
                assert!(schema.objects[0].columns[0].is_primary_key);
                assert_eq!(
                    schema.objects[0].columns[1].default_value.as_deref(),
                    Some("0")
                );
                assert!(schema.objects[0].foreign_keys.is_empty());

                let res = drv
                    .execute_read("analytics", "SELECT id, score, note FROM `events`", None)
                    .await
                    .unwrap();
                assert_eq!(res.rows.len(), 2);
                assert_eq!(
                    res.rows[0],
                    vec![Value::Int(10), Value::Float(3.5), Value::Null]
                );
                assert_eq!(
                    res.rows[1],
                    vec![Value::Int(11), Value::Float(7.25), Value::Text("ok".into())]
                );

                let page = drv
                    .fetch_page(
                        "analytics",
                        PageRequest {
                            object: "events".into(),
                            limit: 50,
                            offset: 0,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(page.total_count, Some(2));
                assert_eq!(page.rows.len(), 2);

                let (tx, mut rx) = tokio::sync::mpsc::channel(8);
                let sent = drv
                    .stream_read(
                        "analytics",
                        ReadSource::Query("SELECT id, score, note FROM `events`".into()),
                        1,
                        tx,
                    )
                    .await
                    .unwrap();
                assert_eq!(sent, 2);
                assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
                assert!(matches!(rx.recv().await, Some(ReadBatch::Rows(_))));
                assert!(matches!(rx.recv().await, Some(ReadBatch::Rows(_))));
                assert!(rx.recv().await.is_none());

                let quits_before_write = opcodes.lock().unwrap().iter().filter(|&&b| b == 0x01).count();
                let wr = drv
                    .execute_write("analytics", "INSERT INTO `events` VALUES (12, 1.0, 'x')")
                    .await
                    .unwrap();
                assert_eq!(wr.rows_affected, 3);
                for _ in 0..20 {
                    if opcodes.lock().unwrap().iter().filter(|&&b| b == 0x01).count()
                        > quits_before_write
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let quits_after_write = opcodes.lock().unwrap().iter().filter(|&&b| b == 0x01).count();
                assert!(
                    quits_after_write > quits_before_write,
                    "{engine:?} execute_write must disconnect (COM_QUIT) to prevent session leakage"
                );

                let view_ddl = drv
                    .view_definition("analytics", None, "events_v")
                    .await
                    .unwrap();
                assert_eq!(
                    view_ddl.as_deref(),
                    Some("CREATE VIEW `events_v` AS SELECT * FROM `events`")
                );

                // Row import (StopKeep) via text-protocol COM_QUERY with batch + single-row fallback.
                let (imp_tx, imp_rx) = tokio::sync::mpsc::channel(4);
                let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel(8);
                let stop_plan = RowImportPlan {
                    create_table_sql: None,
                    target_table: "events".into(),
                    columns: vec!["id".into(), "score".into(), "note".into()],
                    single_transaction: false,
                    on_error: RowErrorPolicy::StopKeep,
                };
                tokio::spawn(async move {
                    let _ = imp_tx
                        .send(ImportBatchMsg::Batch(vec![
                            ImportedRow {
                                row_number: 1,
                                values: vec![Value::Int(1), Value::Float(1.5), Value::Text("ok".into())],
                            },
                            ImportedRow {
                                row_number: 2,
                                values: vec![Value::Int(2), Value::Float(2.5), Value::Text("bad".into())],
                            },
                        ]))
                        .await;
                    let _ = imp_tx.send(ImportBatchMsg::Finish).await;
                });
                let stop_out = drv
                    .import_rows("analytics", stop_plan, imp_rx, prog_tx)
                    .await
                    .unwrap();
                while prog_rx.recv().await.is_some() {}
                assert_eq!(stop_out.inserted, 1);
                assert_eq!(stop_out.failed_count, 1);
                assert!(!stop_out.rolled_back);
                assert_eq!(stop_out.fatal_error.as_ref().map(|f| f.row_number), Some(2));

                // Row import (Skip) via text-protocol COM_QUERY with special-character escaping.
                let (imp_tx, imp_rx) = tokio::sync::mpsc::channel(4);
                let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel(8);
                let skip_plan = RowImportPlan {
                    create_table_sql: None,
                    target_table: "events".into(),
                    columns: vec!["id".into(), "score".into(), "note".into()],
                    single_transaction: false,
                    on_error: RowErrorPolicy::Skip,
                };
                tokio::spawn(async move {
                    let _ = imp_tx
                        .send(ImportBatchMsg::Batch(vec![
                            ImportedRow {
                                row_number: 1,
                                values: vec![
                                    Value::Int(3),
                                    Value::Float(f64::NAN),
                                    Value::Text("it's\\ok\0".into()),
                                ],
                            },
                            ImportedRow {
                                row_number: 2,
                                values: vec![Value::Int(4), Value::Float(4.5), Value::Text("bad".into())],
                            },
                        ]))
                        .await;
                    let _ = imp_tx.send(ImportBatchMsg::Finish).await;
                });
                let skip_out = drv
                    .import_rows("analytics", skip_plan, imp_rx, prog_tx)
                    .await
                    .unwrap();
                while prog_rx.recv().await.is_some() {}
                assert_eq!(skip_out.inserted, 1);
                assert_eq!(skip_out.failed_count, 1);
                assert!(!skip_out.rolled_back);

                let scr = drv
                    .execute_script(
                        "analytics",
                        &[
                            "INSERT INTO `events` VALUES (13, 2.0, 'y')".into(),
                            "SELECT id, score, note FROM `events`".into(),
                        ],
                        true,
                        Some(1),
                    )
                    .await
                    .unwrap();
                assert_eq!(scr.statements_executed, 2);
                assert_eq!(scr.total_rows_affected, 3);
                assert!(scr.last_result.as_ref().unwrap().truncated);
                assert_eq!(scr.last_result.as_ref().unwrap().rows.len(), 1);
                assert_eq!(drv.cancels_fired(), 0);

                drv.close().await.unwrap();
                handle.abort();

                let ops = opcodes.lock().unwrap().clone();
                assert!(
                    !ops.contains(&0x1f),
                    "{engine:?} must never send COM_RESET_CONNECTION: {ops:?}"
                );
                assert!(
                    !ops.contains(&0x16),
                    "{engine:?} must never send COM_STMT_PREPARE: {ops:?}"
                );

                let seen_sql = queries.lock().unwrap().clone();
                assert!(
                    seen_sql.iter().any(|q| q.contains(
                        "INSERT INTO `analytics`.`events` (`id`, `score`, `note`) VALUES (3, NULL, 'it''s\\\\ok\\0')"
                    )),
                    "{engine:?} missing escaped text-protocol batch/row INSERT: {seen_sql:?}"
                );
                for bad_kw in [
                    "TRANSACTION READ ONLY",
                    "TRANSACTION READ WRITE",
                    "START TRANSACTION",
                    "ROLLBACK",
                    "SAVEPOINT",
                    "KEY_COLUMN_USAGE",
                    "GENERATION_EXPRESSION",
                    "SRS_ID",
                ] {
                    assert!(
                        !seen_sql
                            .iter()
                            .any(|q| q.to_ascii_uppercase().contains(bad_kw)),
                        "{engine:?} emitted forbidden SQL `{bad_kw}`: {seen_sql:?}"
                    );
                }
            }
        }
    }
}
