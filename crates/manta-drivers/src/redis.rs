//! Redis / Valkey driver implementing RESP2 over TCP/TLS with optional SSH tunnel.
//!
//! Exposes `DataModel::KeyValue` through `DriverAdapter`:
//! - `list_databases`: `db0`..`dbN` (from `CONFIG GET databases`, fallback `db0..db15`).
//! - `get_schema`: scans keys and groups them into `*` (all keys) plus top `prefix:*` keyspaces.
//! - `fetch_page`: `SCAN` with glob/prefix filter + `TYPE` + `TTL` + value inspection for
//!   `string`, `hash`, `list`, `set`, `zset`.
//! - `execute_read` / `execute_write`: Redis CLI command execution with strict read-only
//!   allowlist on `execute_read`.
//! - `apply_edits` / `apply_mutations`: inline value & TTL editing (`EXPIRE`/`PERSIST`),
//!   key creation, and `DEL`.

use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, ObjectSchema, PageRequest,
    QueryResult, RowMutation, SchemaSummary, SortDirection, Value,
};
use manta_core::{MantaError, Result};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, MutexGuard};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::ssh::{ActiveTunnel, SshTunnelManager};
use crate::tls::build_rustls_config;

const DEFAULT_REDIS_PORT: u16 = 6379;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const SCAN_LIMIT: usize = 2_000;
const COLLECTION_ITEM_CAP: usize = 200;

/// RESP2 wire value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RespValue {
    Simple(String),
    Error(String),
    Integer(i64),
    Bulk(Option<Vec<u8>>),
    Array(Option<Vec<RespValue>>),
}

impl RespValue {
    fn as_text(&self) -> Option<String> {
        match self {
            Self::Simple(s) => Some(s.clone()),
            Self::Bulk(Some(b)) => Some(String::from_utf8_lossy(b).into_owned()),
            Self::Integer(i) => Some(i.to_string()),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(i) => Some(*i),
            Self::Simple(s) => s.parse().ok(),
            Self::Bulk(Some(b)) => std::str::from_utf8(b).ok()?.parse().ok(),
            _ => None,
        }
    }
}

enum RedisStream {
    Tcp(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for RedisStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match &mut *self {
            Self::Tcp(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for RedisStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match &mut *self {
            Self::Tcp(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            Self::Tcp(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            Self::Tcp(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

struct RedisConn {
    reader: BufReader<RedisStream>,
    selected_db: u32,
    /// Set while a reply is outstanding. A dropped or failed command leaves it set, because the
    /// next read would get that command's reply.
    interrupted: bool,
}

impl RedisConn {
    async fn send_cmd(&mut self, args: &[&str]) -> Result<RespValue> {
        if self.interrupted {
            return Err(MantaError::Connection("Redis connection was interrupted".into()));
        }
        self.interrupted = true;
        let mut wire = Vec::with_capacity(64);
        wire.extend_from_slice(format!("*{}\r\n", args.len()).as_bytes());
        for a in args {
            wire.extend_from_slice(format!("${}\r\n", a.len()).as_bytes());
            wire.extend_from_slice(a.as_bytes());
            wire.extend_from_slice(b"\r\n");
        }
        self.reader
            .get_mut()
            .write_all(&wire)
            .await
            .map_err(|e| MantaError::Connection(format!("Redis write failed: {e}")))?;
        self.reader
            .get_mut()
            .flush()
            .await
            .map_err(|e| MantaError::Connection(format!("Redis flush failed: {e}")))?;

        let resp = read_resp(&mut self.reader).await?;
        self.interrupted = false;
        if let RespValue::Error(msg) = resp {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("noauth") || lower.contains("wrongpass") || lower.contains("noperm") {
                return Err(MantaError::Auth(msg));
            }
            return Err(MantaError::Driver(msg));
        }
        Ok(resp)
    }

    async fn select_db(&mut self, db: u32) -> Result<()> {
        if self.selected_db == db {
            return Ok(());
        }
        let s = db.to_string();
        self.send_cmd(&["SELECT", &s]).await?;
        self.selected_db = db;
        Ok(())
    }
}

fn read_resp<'a>(
    reader: &'a mut BufReader<RedisStream>,
) -> Pin<Box<dyn std::future::Future<Output = Result<RespValue>> + Send + 'a>> {
    Box::pin(async move {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| MantaError::Connection(format!("Redis read failed: {e}")))?;
        if n == 0 {
            return Err(MantaError::Connection("Redis server closed connection".into()));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let Some((prefix, rest)) = trimmed.as_bytes().split_first() else {
            return Err(MantaError::Driver("empty RESP frame".into()));
        };
        let rest_str = std::str::from_utf8(rest)
            .map_err(|e| MantaError::Driver(format!("invalid UTF-8 in RESP header: {e}")))?;
        match *prefix {
            b'+' => Ok(RespValue::Simple(rest_str.to_string())),
            b'-' => Ok(RespValue::Error(rest_str.to_string())),
            b':' => {
                let v = rest_str.parse::<i64>().map_err(|e| {
                    MantaError::Driver(format!("invalid RESP integer '{rest_str}': {e}"))
                })?;
                Ok(RespValue::Integer(v))
            }
            b'$' => {
                let len = rest_str.parse::<isize>().map_err(|e| {
                    MantaError::Driver(format!("invalid RESP bulk length '{rest_str}': {e}"))
                })?;
                if len < 0 {
                    return Ok(RespValue::Bulk(None));
                }
                let mut buf = vec![0u8; len as usize];
                reader
                    .read_exact(&mut buf)
                    .await
                    .map_err(|e| MantaError::Connection(format!("Redis bulk read failed: {e}")))?;
                let mut crlf = [0u8; 2];
                reader
                    .read_exact(&mut crlf)
                    .await
                    .map_err(|e| MantaError::Connection(format!("Redis CRLF read failed: {e}")))?;
                Ok(RespValue::Bulk(Some(buf)))
            }
            b'*' => {
                let len = rest_str.parse::<isize>().map_err(|e| {
                    MantaError::Driver(format!("invalid RESP array length '{rest_str}': {e}"))
                })?;
                if len < 0 {
                    return Ok(RespValue::Array(None));
                }
                let mut items = Vec::with_capacity(len as usize);
                for _ in 0..len {
                    items.push(read_resp(reader).await?);
                }
                Ok(RespValue::Array(Some(items)))
            }
            other => Err(MantaError::Driver(format!(
                "unsupported RESP frame prefix '{}'",
                other as char
            ))),
        }
    })
}

/// Parses a Redis database label (`"db0"`, `"0"`, `""`) into its numeric DB index.
pub fn parse_db_index(db: &str) -> u32 {
    let trimmed = db.trim();
    let num = trimmed
        .strip_prefix("db")
        .or_else(|| trimmed.strip_prefix("DB"))
        .unwrap_or(trimmed);
    num.parse::<u32>().unwrap_or(0)
}

/// Tokenizes a single Redis CLI command line respecting `'...'`, `"..."`, and backslash escapes.
pub fn parse_cli_tokens(input: &str) -> Result<Vec<String>> {
    manta_core::classifier::redis::parse_cli_tokens(input)
}

/// Strict allowlist of side-effect-free Redis commands permitted on `ReadOnly` connections.
pub fn is_read_only_redis_command(tokens: &[String]) -> bool {
    manta_core::classifier::redis::is_read_only_redis_tokens(tokens)
}

fn redis_host(cfg: &ConnectionConfig) -> String {
    cfg.host
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .unwrap_or("127.0.0.1")
        .to_string()
}

fn default_db_index(cfg: &ConnectionConfig) -> u32 {
    cfg.default_database
        .as_deref()
        .map(parse_db_index)
        .unwrap_or(0)
}

/// TCP (or TLS, through `tunnel` when there is one), `AUTH`, `SELECT` and `PING`.
async fn open_conn(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    tunnel: Option<&ActiveTunnel>,
) -> Result<RedisConn> {
    let host = redis_host(cfg);
    let port = cfg.port.unwrap_or(DEFAULT_REDIS_PORT);
    let (connect_host, connect_port) = match tunnel {
        Some(t) => ("127.0.0.1".to_string(), t.local_port()),
        None => (host.clone(), port),
    };
    let addr = format!("{connect_host}:{connect_port}");
    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| MantaError::Connection(format!("Redis connect timed out: {addr}")))?
        .map_err(|e| MantaError::Connection(format!("Redis connect failed ({addr}): {e}")))?;
    let _ = tcp.set_nodelay(true);

    let stream = if cfg.tls.enabled {
        let tls_cfg = build_rustls_config(&cfg.tls, secrets.tls_client_key_pem.as_deref())?;
        let connector = TlsConnector::from(Arc::new(tls_cfg));
        let server_name = ServerName::try_from(host.clone())
            .map_err(|_| MantaError::Connection(format!("invalid TLS host '{host}'")))?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| MantaError::Connection(format!("Redis TLS handshake failed: {e}")))?;
        RedisStream::Tls(Box::new(tls))
    } else {
        RedisStream::Tcp(tcp)
    };

    let mut conn = RedisConn {
        reader: BufReader::new(stream),
        selected_db: 0,
        interrupted: false,
    };

    let username = cfg
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());
    if let Some(pass) = secrets.password.as_deref().filter(|p| !p.is_empty()) {
        match username {
            Some(user) => {
                conn.send_cmd(&["AUTH", user, pass]).await?;
            }
            None => {
                conn.send_cmd(&["AUTH", pass]).await?;
            }
        }
    }

    let default_db = default_db_index(cfg);
    if default_db != 0 {
        conn.select_db(default_db).await?;
    }
    conn.send_cmd(&["PING"]).await?;

    Ok(conn)
}

/// Async Redis / Valkey adapter.
pub struct RedisDriver {
    conn: Mutex<RedisConn>,
    default_db: u32,
    cfg: ConnectionConfig,
    secrets: ResolvedSecrets,
    tunnel: Option<ActiveTunnel>,
}

impl RedisDriver {
    /// Connects to Redis over TCP (optionally TLS and/or SSH tunnel), authenticates, and `PING`s.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let host = redis_host(cfg);
        let port = cfg.port.unwrap_or(DEFAULT_REDIS_PORT);
        let tunnel = ssh.open_for_connection(cfg, secrets, &host, port).await?;
        let conn = open_conn(cfg, secrets, tunnel.as_ref()).await?;

        Ok(Self {
            conn: Mutex::new(conn),
            default_db: default_db_index(cfg),
            cfg: cfg.clone(),
            secrets: secrets.clone(),
            tunnel,
        })
    }

    /// Locks the connection, replacing it first if it was interrupted. The interrupted command
    /// is never sent again.
    async fn lock(&self) -> Result<MutexGuard<'_, RedisConn>> {
        let mut conn = self.conn.lock().await;
        if conn.interrupted {
            *conn = open_conn(&self.cfg, &self.secrets, self.tunnel.as_ref()).await?;
        }
        Ok(conn)
    }

    /// Locks the connection with `database` selected.
    async fn session(&self, database: &str) -> Result<MutexGuard<'_, RedisConn>> {
        let db_idx = if database.trim().is_empty() {
            self.default_db
        } else {
            parse_db_index(database)
        };
        let mut conn = self.lock().await?;
        conn.select_db(db_idx).await?;
        Ok(conn)
    }

    async fn scan_keys(conn: &mut RedisConn, pattern: &str, max_keys: usize) -> Result<Vec<String>> {
        let mut cursor = String::from("0");
        let mut keys = Vec::new();
        loop {
            let resp = conn
                .send_cmd(&["SCAN", &cursor, "MATCH", pattern, "COUNT", "200"])
                .await?;
            let RespValue::Array(Some(mut parts)) = resp else {
                break;
            };
            if parts.len() < 2 {
                break;
            }
            cursor = parts[0].as_text().unwrap_or_else(|| "0".into());
            if let RespValue::Array(Some(batch)) = parts.remove(1) {
                for item in batch {
                    if let Some(k) = item.as_text() {
                        keys.push(k);
                        if keys.len() >= max_keys {
                            return Ok(keys);
                        }
                    }
                }
            }
            if cursor == "0" {
                break;
            }
        }
        Ok(keys)
    }

    async fn inspect_key(conn: &mut RedisConn, key: &str) -> Result<(String, i64, Value)> {
        let key_type = conn
            .send_cmd(&["TYPE", key])
            .await?
            .as_text()
            .unwrap_or_else(|| "none".into());
        let ttl = conn.send_cmd(&["TTL", key]).await?.as_i64().unwrap_or(-1);
        let value = match key_type.as_str() {
            "string" => match conn.send_cmd(&["GET", key]).await? {
                RespValue::Bulk(Some(bytes)) => match String::from_utf8(bytes) {
                    Ok(s) => Value::Text(s),
                    Err(e) => Value::Bytes(e.into_bytes()),
                },
                _ => Value::Null,
            },
            "hash" => {
                let mut map = serde_json::Map::new();
                if let RespValue::Array(Some(items)) = conn.send_cmd(&["HGETALL", key]).await? {
                    let mut it = items.into_iter();
                    while let (Some(k), Some(v)) = (it.next(), it.next()) {
                        let ks = k.as_text().unwrap_or_default();
                        let vs = v.as_text().unwrap_or_default();
                        map.insert(ks, serde_json::Value::String(vs));
                    }
                }
                Value::Json(serde_json::Value::Object(map))
            }
            "list" => {
                let stop = (COLLECTION_ITEM_CAP - 1).to_string();
                let mut arr = Vec::new();
                if let RespValue::Array(Some(items)) =
                    conn.send_cmd(&["LRANGE", key, "0", &stop]).await?
                {
                    for item in items {
                        arr.push(serde_json::Value::String(
                            item.as_text().unwrap_or_default(),
                        ));
                    }
                }
                Value::Json(serde_json::Value::Array(arr))
            }
            "set" => {
                let mut arr = Vec::new();
                if let RespValue::Array(Some(items)) = conn.send_cmd(&["SMEMBERS", key]).await? {
                    for item in items.into_iter().take(COLLECTION_ITEM_CAP) {
                        arr.push(serde_json::Value::String(
                            item.as_text().unwrap_or_default(),
                        ));
                    }
                }
                Value::Json(serde_json::Value::Array(arr))
            }
            "zset" => {
                let stop = (COLLECTION_ITEM_CAP - 1).to_string();
                let mut arr = Vec::new();
                if let RespValue::Array(Some(items)) = conn
                    .send_cmd(&["ZRANGE", key, "0", &stop, "WITHSCORES"])
                    .await?
                {
                    let mut it = items.into_iter();
                    while let (Some(member), Some(score)) = (it.next(), it.next()) {
                        let mut obj = serde_json::Map::new();
                        obj.insert(
                            "member".into(),
                            serde_json::Value::String(member.as_text().unwrap_or_default()),
                        );
                        obj.insert(
                            "score".into(),
                            serde_json::Value::String(score.as_text().unwrap_or_default()),
                        );
                        arr.push(serde_json::Value::Object(obj));
                    }
                }
                Value::Json(serde_json::Value::Array(arr))
            }
            other => Value::Text(format!("<{other}>")),
        };
        Ok((key_type, ttl, value))
    }

    async fn write_typed_value(
        conn: &mut RedisConn,
        key: &str,
        key_type: &str,
        value: &Value,
    ) -> Result<()> {
        let text = match value {
            Value::Null => String::new(),
            Value::Text(s) => s.clone(),
            Value::Json(j) => j.to_string(),
            other => other.to_string(),
        };
        match key_type {
            "hash" => {
                let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                    MantaError::QueryRejected(format!("hash value must be a JSON object: {e}"))
                })?;
                let obj = parsed.as_object().ok_or_else(|| {
                    MantaError::QueryRejected("hash value must be a JSON object".into())
                })?;
                let _ = conn.send_cmd(&["DEL", key]).await?;
                if !obj.is_empty() {
                    let mut args = vec!["HSET".to_string(), key.to_string()];
                    for (f, v) in obj {
                        args.push(f.clone());
                        args.push(match v {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        });
                    }
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    conn.send_cmd(&refs).await?;
                }
            }
            "list" => {
                let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                    MantaError::QueryRejected(format!("list value must be a JSON array: {e}"))
                })?;
                let arr = parsed.as_array().ok_or_else(|| {
                    MantaError::QueryRejected("list value must be a JSON array".into())
                })?;
                let _ = conn.send_cmd(&["DEL", key]).await?;
                if !arr.is_empty() {
                    let mut args = vec!["RPUSH".to_string(), key.to_string()];
                    for item in arr {
                        args.push(match item {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        });
                    }
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    conn.send_cmd(&refs).await?;
                }
            }
            "set" => {
                let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                    MantaError::QueryRejected(format!("set value must be a JSON array: {e}"))
                })?;
                let arr = parsed.as_array().ok_or_else(|| {
                    MantaError::QueryRejected("set value must be a JSON array".into())
                })?;
                let _ = conn.send_cmd(&["DEL", key]).await?;
                if !arr.is_empty() {
                    let mut args = vec!["SADD".to_string(), key.to_string()];
                    for item in arr {
                        args.push(match item {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        });
                    }
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    conn.send_cmd(&refs).await?;
                }
            }
            "zset" => {
                let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                    MantaError::QueryRejected(format!(
                        "zset value must be a JSON array of {{\"member\",\"score\"}}: {e}"
                    ))
                })?;
                let arr = parsed.as_array().ok_or_else(|| {
                    MantaError::QueryRejected("zset value must be a JSON array".into())
                })?;
                let _ = conn.send_cmd(&["DEL", key]).await?;
                if !arr.is_empty() {
                    let mut args = vec!["ZADD".to_string(), key.to_string()];
                    for item in arr {
                        let member = item
                            .get("member")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| {
                                MantaError::QueryRejected("zset entry missing 'member'".into())
                            })?;
                        let score = item
                            .get("score")
                            .map(|v| match v {
                                serde_json::Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_else(|| "0".into());
                        args.push(score);
                        args.push(member.to_string());
                    }
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    conn.send_cmd(&refs).await?;
                }
            }
            _ => {
                conn.send_cmd(&["SET", key, &text]).await?;
            }
        }
        Ok(())
    }

    async fn apply_ttl(conn: &mut RedisConn, key: &str, ttl: &Value) -> Result<()> {
        let secs = match ttl {
            Value::Null => -1,
            Value::Int(i) => *i,
            Value::Text(s) => s.trim().parse::<i64>().unwrap_or(-1),
            _ => -1,
        };
        if secs < 0 {
            conn.send_cmd(&["PERSIST", key]).await?;
        } else {
            let s = secs.to_string();
            conn.send_cmd(&["EXPIRE", key, &s]).await?;
        }
        Ok(())
    }
}

fn kv_columns() -> Vec<ColumnInfo> {
    vec![
        ColumnInfo {
            name: "key".into(),
            data_type: "string".into(),
            nullable: false,
            is_primary_key: true,
            ..Default::default()
        },
        ColumnInfo {
            name: "type".into(),
            data_type: "string".into(),
            nullable: false,
            ..Default::default()
        },
        ColumnInfo {
            name: "ttl".into(),
            data_type: "integer".into(),
            nullable: true,
            ..Default::default()
        },
        ColumnInfo {
            name: "value".into(),
            data_type: "json".into(),
            nullable: true,
            ..Default::default()
        },
    ]
}

fn resp_to_query_result(cmd_name: &str, resp: RespValue, elapsed_ms: u64, limit: Option<usize>) -> QueryResult {
    match resp {
        RespValue::Array(Some(items)) => {
            if cmd_name.eq_ignore_ascii_case("HGETALL") && items.len().is_multiple_of(2) {
                let mut rows = Vec::new();
                let mut it = items.into_iter();
                while let (Some(f), Some(v)) = (it.next(), it.next()) {
                    rows.push(vec![
                        Value::Text(f.as_text().unwrap_or_default()),
                        Value::Text(v.as_text().unwrap_or_default()),
                    ]);
                }
                let truncated = limit.is_some_and(|l| rows.len() > l);
                if let Some(l) = limit {
                    rows.truncate(l);
                }
                return QueryResult {
                    columns: vec![
                        ColumnInfo {
                            name: "field".into(),
                            data_type: "string".into(),
                            ..Default::default()
                        },
                        ColumnInfo {
                            name: "value".into(),
                            data_type: "string".into(),
                            ..Default::default()
                        },
                    ],
                    rows,
                    execution_time_ms: elapsed_ms,
                    truncated,
                    ..Default::default()
                };
            }
            let total = items.len();
            let truncated = limit.is_some_and(|l| total > l);
            let rows: Vec<Vec<Value>> = items
                .into_iter()
                .take(limit.unwrap_or(total))
                .enumerate()
                .map(|(i, item)| vec![Value::Int(i as i64), resp_to_cell(item)])
                .collect();
            QueryResult {
                columns: vec![
                    ColumnInfo {
                        name: "index".into(),
                        data_type: "integer".into(),
                        ..Default::default()
                    },
                    ColumnInfo {
                        name: "value".into(),
                        data_type: "string".into(),
                        ..Default::default()
                    },
                ],
                rows,
                execution_time_ms: elapsed_ms,
                truncated,
                ..Default::default()
            }
        }
        other => QueryResult {
            columns: vec![ColumnInfo {
                name: "reply".into(),
                data_type: "string".into(),
                ..Default::default()
            }],
            rows: vec![vec![resp_to_cell(other)]],
            execution_time_ms: elapsed_ms,
            ..Default::default()
        },
    }
}

fn resp_to_cell(v: RespValue) -> Value {
    match v {
        RespValue::Simple(s) | RespValue::Error(s) => Value::Text(s),
        RespValue::Integer(i) => Value::Int(i),
        RespValue::Bulk(None) | RespValue::Array(None) => Value::Null,
        RespValue::Bulk(Some(b)) => match String::from_utf8(b) {
            Ok(s) => Value::Text(s),
            Err(e) => Value::Bytes(e.into_bytes()),
        },
        RespValue::Array(Some(items)) => Value::Json(serde_json::Value::Array(
            items
                .into_iter()
                .map(|i| match resp_to_cell(i) {
                    Value::Null => serde_json::Value::Null,
                    Value::Int(n) => serde_json::Value::Number(n.into()),
                    Value::Text(s) => serde_json::Value::String(s),
                    Value::Json(j) => j,
                    other => serde_json::Value::String(other.to_string()),
                })
                .collect(),
        )),
    }
}

#[async_trait]
impl DriverAdapter for RedisDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::Redis
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::KeyValue,
            supports_schemas: false,
            supports_transactions: false,
            supports_explain: false,
            supports_cancel: false,
            supports_inline_edit: true,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let mut conn = self.lock().await?;
        let count = match conn.send_cmd(&["CONFIG", "GET", "databases"]).await {
            Ok(RespValue::Array(Some(items))) if items.len() >= 2 => items[1]
                .as_i64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0 && n <= 128)
                .unwrap_or(16),
            _ => 16,
        };
        Ok((0..count).map(|i| format!("db{i}")).collect())
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let mut conn = self.session(database).await?;
        let db_idx = conn.selected_db;

        if let Some(obj) = object {
            return Ok(SchemaSummary {
                database: format!("db{db_idx}"),
                objects: vec![ObjectSchema {
                    name: obj.to_string(),
                    schema: None,
                    kind: "keyspace".into(),
                    columns: kv_columns(),
                    indexes: Vec::new(),
                    foreign_keys: Vec::new(),
                }],
            });
        }

        let keys = Self::scan_keys(&mut conn, "*", 500).await?;
        let mut prefixes: BTreeMap<String, usize> = BTreeMap::new();
        for key in &keys {
            if let Some((prefix, _)) = key.split_once(':')
                && !prefix.is_empty()
            {
                *prefixes.entry(format!("{prefix}:*")).or_default() += 1;
            }
        }

        let mut objects = vec![ObjectSchema {
            name: "*".into(),
            schema: None,
            kind: "keyspace".into(),
            columns: kv_columns(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        }];
        for (prefix, _) in prefixes.into_iter().take(64) {
            objects.push(ObjectSchema {
                name: prefix,
                schema: None,
                kind: "keyspace".into(),
                columns: kv_columns(),
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            });
        }

        Ok(SchemaSummary {
            database: format!("db{db_idx}"),
            objects,
        })
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let start = Instant::now();
        let mut conn = self.session(database).await?;

        let pattern = match req.filter.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
            Some(f) => {
                if f.contains('*') || f.contains('?') || f.contains('[') {
                    f.to_string()
                } else {
                    format!("*{f}*")
                }
            }
            None => {
                let obj = req.object.trim();
                if obj.is_empty() {
                    "*".to_string()
                } else {
                    obj.to_string()
                }
            }
        };

        let mut keys = Self::scan_keys(&mut conn, &pattern, SCAN_LIMIT).await?;
        keys.sort();
        keys.dedup();
        let total = keys.len() as u64;

        let mut rows = Vec::new();
        for key in keys
            .into_iter()
            .skip(req.offset as usize)
            .take(req.limit.max(1))
        {
            let (ty, ttl, val) = Self::inspect_key(&mut conn, &key).await?;
            rows.push(vec![
                Value::Text(key),
                Value::Text(ty),
                Value::Int(ttl),
                val,
            ]);
        }

        if let Some(sort) = req.sort.first() {
            let col_idx = match sort.column.as_str() {
                "key" => 0,
                "type" => 1,
                "ttl" => 2,
                "value" => 3,
                _ => 0,
            };
            rows.sort_by(|a, b| {
                let ord = a[col_idx].to_string().cmp(&b[col_idx].to_string());
                if sort.direction == SortDirection::Desc {
                    ord.reverse()
                } else {
                    ord
                }
            });
        }

        Ok(QueryResult {
            columns: kv_columns(),
            rows,
            rows_affected: 0,
            execution_time_ms: start.elapsed().as_millis() as u64,
            truncated: total as usize >= SCAN_LIMIT,
            total_count: Some(total),
            row_ids: Vec::new(),
        })
    }

    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let tokens = parse_cli_tokens(query.trim())?;
        if tokens.is_empty() {
            return Err(MantaError::QueryRejected("empty Redis command".into()));
        }
        if !is_read_only_redis_command(&tokens) {
            return Err(MantaError::QueryRejected(format!(
                "Redis command '{}' is not read-only",
                tokens[0]
            )));
        }
        let mut conn = self.session(database).await?;

        let start = Instant::now();
        let refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let resp = conn.send_cmd(&refs).await?;
        Ok(resp_to_query_result(
            &tokens[0],
            resp,
            start.elapsed().as_millis() as u64,
            limit,
        ))
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let tokens = parse_cli_tokens(statement.trim())?;
        if tokens.is_empty() {
            return Err(MantaError::QueryRejected("empty Redis command".into()));
        }
        let mut conn = self.session(database).await?;

        let start = Instant::now();
        let refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
        let resp = conn.send_cmd(&refs).await?;
        let mut qr = resp_to_query_result(
            &tokens[0],
            resp,
            start.elapsed().as_millis() as u64,
            None,
        );
        qr.rows_affected = 1;
        Ok(qr)
    }

    async fn apply_edits(&self, database: &str, table: &str, edits: &[CellEdit]) -> Result<u64> {
        let mutations: Vec<RowMutation> = edits.iter().cloned().map(RowMutation::Update).collect();
        self.apply_mutations(database, table, &mutations).await
    }

    async fn apply_mutations(
        &self,
        database: &str,
        _table: &str,
        mutations: &[RowMutation],
    ) -> Result<u64> {
        let mut conn = self.session(database).await?;

        let mut applied = 0u64;
        for m in mutations {
            match m {
                RowMutation::Update(edit) => {
                    let key = edit
                        .primary_key
                        .iter()
                        .find(|(c, _)| c == "key")
                        .map(|(_, v)| v.to_string())
                        .ok_or_else(|| {
                            MantaError::QueryRejected("Redis edit requires 'key' primary key".into())
                        })?;
                    let mut updates: HashMap<&str, &Value> = HashMap::new();
                    updates.insert(edit.column.as_str(), &edit.new_value);
                    for (c, v) in &edit.extra_sets {
                        updates.insert(c.as_str(), v);
                    }
                    if let Some(new_val) = updates.get("value") {
                        let cur_type = conn
                            .send_cmd(&["TYPE", &key])
                            .await?
                            .as_text()
                            .unwrap_or_else(|| "string".into());
                        let target_type = updates
                            .get("type")
                            .map(|v| v.to_string())
                            .unwrap_or(cur_type);
                        Self::write_typed_value(&mut conn, &key, &target_type, new_val).await?;
                    }
                    if let Some(new_ttl) = updates.get("ttl") {
                        Self::apply_ttl(&mut conn, &key, new_ttl).await?;
                    }
                    applied += 1;
                }
                RowMutation::Insert(ins) => {
                    let map: HashMap<&str, &Value> =
                        ins.values.iter().map(|(c, v)| (c.as_str(), v)).collect();
                    let key = map
                        .get("key")
                        .map(|v| v.to_string())
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            MantaError::QueryRejected("Redis insert requires a non-empty 'key'".into())
                        })?;
                    let key_type = map
                        .get("type")
                        .map(|v| v.to_string().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "string".into());
                    let empty_val = Value::Text(String::new());
                    let val = map.get("value").copied().unwrap_or(&empty_val);
                    Self::write_typed_value(&mut conn, &key, &key_type, val).await?;
                    if let Some(ttl) = map.get("ttl") {
                        Self::apply_ttl(&mut conn, &key, ttl).await?;
                    }
                    applied += 1;
                }
                RowMutation::Delete(del) => {
                    let key = del
                        .primary_key
                        .iter()
                        .find(|(c, _)| c == "key")
                        .map(|(_, v)| v.to_string())
                        .ok_or_else(|| {
                            MantaError::QueryRejected("Redis delete requires 'key' primary key".into())
                        })?;
                    conn.send_cmd(&["DEL", &key]).await?;
                    applied += 1;
                }
            }
        }
        Ok(applied)
    }

    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::EnvTag;
    use manta_core::driver::{RowDelete, RowInsert};
    use tokio::net::TcpListener;

    type MockRedisStore = Arc<std::sync::Mutex<BTreeMap<String, (String, i64, String)>>>;

    #[derive(Clone, Default)]
    struct Mock {
        store: MockRedisStore,
        /// Every command received, with the database its connection had selected.
        log: Arc<std::sync::Mutex<Vec<(u32, Vec<String>)>>>,
        /// A command line whose next reply is held back.
        delayed: Arc<std::sync::Mutex<Option<String>>>,
    }

    impl Mock {
        fn delay(&self, command: &str) {
            *self.delayed.lock().unwrap() = Some(command.into());
        }

        fn log(&self) -> Vec<(u32, Vec<String>)> {
            self.log.lock().unwrap().clone()
        }
    }

    async fn connect_mock() -> (RedisDriver, Mock, tokio::task::JoinHandle<()>) {
        let (port, mock, handle) = spawn_mock_redis().await;
        let mut cfg = ConnectionConfig::new("redis-test", EngineKind::Redis, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        cfg.port = Some(port);
        let ssh = Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-redis-test-kh"),
        ));
        let drv = RedisDriver::connect(&cfg, &ResolvedSecrets::default(), ssh)
            .await
            .unwrap();
        (drv, mock, handle)
    }

    async fn spawn_mock_redis() -> (u16, Mock, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mock = Mock::default();
        {
            let mut m = mock.store.lock().unwrap();
            m.insert("user:1".into(), ("string".into(), 120, "alice".into()));
            m.insert("user:2".into(), ("hash".into(), -1, "name=bob".into()));
            m.insert("session:abc".into(), ("list".into(), 60, "a,b".into()));
        }
        let server = mock.clone();
        let handle = tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let server = server.clone();
                tokio::spawn(async move {
                    let store = server.store.clone();
                    let mut db = 0;
                    let mut reader = BufReader::new(RedisStream::Tcp(sock));
                    while let Ok(RespValue::Array(Some(args))) = read_resp(&mut reader).await {
                        let toks: Vec<String> =
                            args.into_iter().filter_map(|v| v.as_text()).collect();
                        let cmd = toks
                            .first()
                            .map(|s| s.to_ascii_uppercase())
                            .unwrap_or_default();
                        server.log.lock().unwrap().push((db, toks.clone()));
                        if cmd == "SELECT" {
                            db = toks.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                        }
                        let reply: Vec<u8> = match cmd.as_str() {
                            "PING" => b"+PONG\r\n".to_vec(),
                            "SELECT" | "AUTH" => b"+OK\r\n".to_vec(),
                            "CONFIG" => b"*2\r\n$9\r\ndatabases\r\n$1\r\n4\r\n".to_vec(),
                            "SCAN" => {
                                let pat = toks.get(3).map(String::as_str).unwrap_or("*");
                                let prefix = pat.trim_end_matches('*');
                                let guard = store.lock().unwrap();
                                let matched: Vec<String> = guard
                                    .keys()
                                    .filter(|k| pat == "*" || k.starts_with(prefix))
                                    .cloned()
                                    .collect();
                                let mut out = format!("*2\r\n$1\r\n0\r\n*{}\r\n", matched.len());
                                for k in matched {
                                    out.push_str(&format!("${}\r\n{k}\r\n", k.len()));
                                }
                                out.into_bytes()
                            }
                            "TYPE" => {
                                let k = toks.get(1).cloned().unwrap_or_default();
                                let guard = store.lock().unwrap();
                                let ty = guard
                                    .get(&k)
                                    .map(|e| e.0.as_str())
                                    .unwrap_or("none");
                                format!("+{ty}\r\n").into_bytes()
                            }
                            "TTL" => {
                                let k = toks.get(1).cloned().unwrap_or_default();
                                let guard = store.lock().unwrap();
                                let ttl = guard.get(&k).map(|e| e.1).unwrap_or(-2);
                                format!(":{ttl}\r\n").into_bytes()
                            }
                            "GET" => {
                                let k = toks.get(1).cloned().unwrap_or_default();
                                let guard = store.lock().unwrap();
                                match guard.get(&k) {
                                    Some((_, _, v)) => format!("${}\r\n{v}\r\n", v.len()).into_bytes(),
                                    None => b"$-1\r\n".to_vec(),
                                }
                            }
                            "HGETALL" => {
                                b"*2\r\n$4\r\nname\r\n$3\r\nbob\r\n".to_vec()
                            }
                            "LRANGE" => {
                                b"*2\r\n$1\r\na\r\n$1\r\nb\r\n".to_vec()
                            }
                            "SET" => {
                                let k = toks.get(1).cloned().unwrap_or_default();
                                let v = toks.get(2).cloned().unwrap_or_default();
                                let mut guard = store.lock().unwrap();
                                let ttl = guard.get(&k).map(|e| e.1).unwrap_or(-1);
                                guard.insert(k, ("string".into(), ttl, v));
                                b"+OK\r\n".to_vec()
                            }
                            "EXPIRE" => {
                                let k = toks.get(1).cloned().unwrap_or_default();
                                let ttl = toks.get(2).and_then(|s| s.parse().ok()).unwrap_or(-1);
                                let mut guard = store.lock().unwrap();
                                if let Some(e) = guard.get_mut(&k) {
                                    e.1 = ttl;
                                }
                                b":1\r\n".to_vec()
                            }
                            "PERSIST" => {
                                let k = toks.get(1).cloned().unwrap_or_default();
                                let mut guard = store.lock().unwrap();
                                if let Some(e) = guard.get_mut(&k) {
                                    e.1 = -1;
                                }
                                b":1\r\n".to_vec()
                            }
                            "DEL" => {
                                let k = toks.get(1).cloned().unwrap_or_default();
                                let mut guard = store.lock().unwrap();
                                let removed = i64::from(guard.remove(&k).is_some());
                                format!(":{removed}\r\n").into_bytes()
                            }
                            _ => b"-ERR unknown command\r\n".to_vec(),
                        };
                        let line = toks.join(" ");
                        let held = server.delayed.lock().unwrap().take_if(|d| *d == line);
                        if held.is_some() {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                        let _ = reader.get_mut().write_all(&reply).await;
                        let _ = reader.get_mut().flush().await;
                    }
                });
            }
        });
        (port, mock, handle)
    }

    #[tokio::test]
    async fn redis_driver_end_to_end_key_browser_ttl_and_cli() {
        let (drv, _mock, handle) = connect_mock().await;

        assert_eq!(drv.engine(), EngineKind::Redis);
        assert_eq!(drv.capabilities().data_model, DataModel::KeyValue);
        assert_eq!(drv.list_databases().await.unwrap(), vec!["db0", "db1", "db2", "db3"]);

        let schema = drv.get_schema("db0", None).await.unwrap();
        let names: Vec<&str> = schema.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, vec!["*", "session:*", "user:*"]);

        let page = drv
            .fetch_page(
                "db0",
                PageRequest {
                    object: "user:*".into(),
                    limit: 50,
                    offset: 0,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total_count, Some(2));
        assert_eq!(page.rows[0][0], Value::Text("user:1".into()));
        assert_eq!(page.rows[0][2], Value::Int(120));
        assert_eq!(page.rows[0][3], Value::Text("alice".into()));

        // Read-only CLI allows GET, rejects SET.
        let get_res = drv.execute_read("db0", "GET user:1", None).await.unwrap();
        assert_eq!(get_res.rows[0][0], Value::Text("alice".into()));
        assert!(drv.execute_read("db0", "SET user:1 hacked", None).await.is_err());

        // Write CLI + inline mutations (update value + TTL, insert, delete).
        drv.execute_write("db0", "SET \"temp:1\" \"hello world\"")
            .await
            .unwrap();
        drv.apply_mutations(
            "db0",
            "*",
            &[
                RowMutation::Update(CellEdit {
                    primary_key: vec![("key".into(), Value::Text("user:1".into()))],
                    column: "value".into(),
                    new_value: Value::Text("alice-updated".into()),
                    extra_sets: vec![("ttl".into(), Value::Int(300))],
                    limit_one: false,
                    unset_columns: Vec::new(),
                }),
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("key".into(), Value::Text("user:3".into())),
                        ("value".into(), Value::Text("carol".into())),
                        ("ttl".into(), Value::Int(45)),
                    ],
                }),
                RowMutation::Delete(RowDelete {
                    primary_key: vec![("key".into(), Value::Text("temp:1".into()))],
                    limit_one: false,
                }),
            ],
        )
        .await
        .unwrap();

        let after = drv.execute_read("db0", "GET user:1", None).await.unwrap();
        assert_eq!(after.rows[0][0], Value::Text("alice-updated".into()));
        let ttl_after = drv.execute_read("db0", "TTL user:1", None).await.unwrap();
        assert_eq!(ttl_after.rows[0][0], Value::Int(300));
        let added = drv.execute_read("db0", "GET user:3", None).await.unwrap();
        assert_eq!(added.rows[0][0], Value::Text("carol".into()));

        handle.abort();
    }

    #[tokio::test]
    async fn an_interrupted_command_does_not_shift_later_replies() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("GET user:2");
        let dropped = tokio::time::timeout(
            Duration::from_millis(100),
            drv.execute_read("db0", "GET user:2", None),
        )
        .await;
        assert!(dropped.is_err());

        let got = drv.execute_read("db0", "GET user:1", None).await.unwrap();
        assert_eq!(got.rows[0][0], Value::Text("alice".into()));
        let sent = mock.log().iter().filter(|(_, c)| c.join(" ") == "GET user:2").count();
        assert_eq!(sent, 1);
    }

    #[tokio::test]
    async fn an_interrupted_select_does_not_leave_the_wrong_database() {
        let (drv, mock, _server) = connect_mock().await;
        mock.delay("SELECT 1");
        let dropped = tokio::time::timeout(
            Duration::from_millis(100),
            drv.execute_write("db1", "SET a 1"),
        )
        .await;
        assert!(dropped.is_err());

        drv.execute_write("db0", "SET b 2").await.unwrap();
        let writes: Vec<(u32, String)> = mock
            .log()
            .into_iter()
            .filter(|(_, c)| c[0] == "SET")
            .map(|(db, c)| (db, c.join(" ")))
            .collect();
        assert_eq!(writes, vec![(0, "SET b 2".to_string())]);
    }

    #[test]
    fn cli_tokenizer_handles_quotes_and_escapes() {
        let toks = parse_cli_tokens(r#"SET "user:1" '{"name":"a b"}' EX 60"#).unwrap();
        assert_eq!(toks, vec!["SET", "user:1", r#"{"name":"a b"}"#, "EX", "60"]);
        assert!(parse_cli_tokens("SET \"unterminated").is_err());
    }
}
