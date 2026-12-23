//! ClickHouse driver speaking the ClickHouse HTTP/HTTPS interface (`JSONCompact` format),
//! with optional SSH tunnel and rustls TLS (`ring` provider).

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, ObjectSchema, PageRequest,
    QueryResult, RowMutation, SchemaSummary, Value,
};
use manta_core::{MantaError, Result};
use rustls::pki_types::ServerName;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::sql_util::{build_page_sql, quote_ident};
use crate::ssh::{ActiveTunnel, SshTunnelManager};
use crate::tls::build_rustls_config;

const DEFAULT_HTTP_PORT: u16 = 8123;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HTTP_RESPONSE_BYTES: usize = 128 * 1024 * 1024;

/// Async ClickHouse adapter backed by the HTTP `JSONCompact` API.
pub struct ClickHouseDriver {
    connect_host: String,
    connect_port: u16,
    tls_server_name: String,
    tls_connector: Option<TlsConnector>,
    username: Option<String>,
    password: Option<String>,
    default_database: String,
    _tunnel: Option<ActiveTunnel>,
}

#[derive(Debug, Deserialize)]
struct JsonCompactMeta {
    name: String,
    #[serde(rename = "type")]
    data_type: String,
}

#[derive(Debug, Deserialize)]
struct JsonCompactResponse {
    #[serde(default)]
    meta: Vec<JsonCompactMeta>,
    #[serde(default)]
    data: Vec<Vec<serde_json::Value>>,
    #[serde(default)]
    rows_before_limit_at_least: Option<u64>,
}

impl ClickHouseDriver {
    /// Connects to a ClickHouse server (HTTP/HTTPS), verifying reachability with `SELECT 1`.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let host = cfg
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or("127.0.0.1")
            .to_string();
        let port = cfg.port.unwrap_or(DEFAULT_HTTP_PORT);
        let tunnel = ssh.open_for_connection(cfg, secrets, &host, port).await?;
        let (connect_host, connect_port) = match &tunnel {
            Some(t) => ("127.0.0.1".to_string(), t.local_port()),
            None => (host.clone(), port),
        };
        let tls_connector = if cfg.tls.enabled {
            let tls_cfg = build_rustls_config(&cfg.tls, secrets.tls_client_key_pem.as_deref())?;
            Some(TlsConnector::from(Arc::new(tls_cfg)))
        } else {
            None
        };
        let default_database = cfg
            .default_database
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or("default")
            .to_string();

        let driver = Self {
            connect_host,
            connect_port,
            tls_server_name: host,
            tls_connector,
            username: cfg.username.clone().filter(|u| !u.trim().is_empty()),
            password: secrets.password.clone(),
            default_database,
            _tunnel: tunnel,
        };

        // Verify connectivity & credentials up front.
        driver.post_query(None, "SELECT 1", false, None).await?;
        Ok(driver)
    }

    async fn post_query(
        &self,
        database: Option<&str>,
        sql: &str,
        json_compact: bool,
        readonly: Option<u8>,
    ) -> Result<String> {
        let db = database
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or(self.default_database.as_str());

        let mut query_params = vec![format!("database={}", percent_encode(db))];
        if json_compact {
            query_params.push("default_format=JSONCompact".into());
        }
        if let Some(ro) = readonly {
            query_params.push(format!("readonly={ro}"));
        }
        let target = format!("/?{}", query_params.join("&"));

        let mut req = String::new();
        req.push_str(&format!("POST {target} HTTP/1.1\r\n"));
        req.push_str(&format!(
            "Host: {}:{}\r\n",
            self.tls_server_name, self.connect_port
        ));
        req.push_str("Connection: close\r\n");
        req.push_str("Content-Type: text/plain; charset=utf-8\r\n");
        if let Some(user) = &self.username {
            req.push_str(&format!("X-ClickHouse-User: {}\r\n", sanitize_header(user)));
        }
        if let Some(pass) = &self.password {
            req.push_str(&format!("X-ClickHouse-Key: {}\r\n", sanitize_header(pass)));
        }
        req.push_str(&format!("Content-Length: {}\r\n\r\n", sql.len()));
        req.push_str(sql);

        let addr = format!("{}:{}", self.connect_host, self.connect_port);
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr))
            .await
            .map_err(|_| MantaError::Connection(format!("ClickHouse connect timed out: {addr}")))?
            .map_err(|e| MantaError::Connection(format!("ClickHouse connect failed ({addr}): {e}")))?;

        let raw = if let Some(connector) = &self.tls_connector {
            let server_name = ServerName::try_from(self.tls_server_name.clone())
                .map_err(|_| MantaError::Connection(format!("invalid TLS host '{}'", self.tls_server_name)))?;
            let mut tls_stream = connector
                .connect(server_name, tcp)
                .await
                .map_err(|e| MantaError::Connection(format!("ClickHouse TLS handshake failed: {e}")))?;
            exchange_http(&mut tls_stream, req.as_bytes()).await?
        } else {
            let mut tcp = tcp;
            exchange_http(&mut tcp, req.as_bytes()).await?
        };

        let (status, body) = parse_http_response(&raw)?;
        if (200..300).contains(&status) {
            Ok(body)
        } else if status == 401 || status == 403 {
            Err(MantaError::Auth(format!(
                "ClickHouse HTTP {status}: {}",
                body.trim()
            )))
        } else {
            Err(MantaError::Driver(format!(
                "ClickHouse HTTP {status}: {}",
                body.trim()
            )))
        }
    }

    async fn query_json_compact(
        &self,
        database: &str,
        sql: &str,
        limit: Option<usize>,
        readonly: Option<u8>,
    ) -> Result<QueryResult> {
        let start = Instant::now();
        let body = self.post_query(Some(database), sql, true, readonly).await?;
        let elapsed_ms = start.elapsed().as_millis() as u64;
        if body.trim().is_empty() {
            return Ok(QueryResult {
                execution_time_ms: elapsed_ms,
                ..Default::default()
            });
        }
        parse_json_compact(&body, limit, elapsed_ms)
    }
}

async fn exchange_http<S>(stream: &mut S, req: &[u8]) -> Result<Vec<u8>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream
        .write_all(req)
        .await
        .map_err(|e| MantaError::Connection(format!("ClickHouse write failed: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| MantaError::Connection(format!("ClickHouse flush failed: {e}")))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| MantaError::Connection(format!("ClickHouse read failed: {e}")))?;
        if n == 0 {
            break;
        }
        if buf.len() + n > MAX_HTTP_RESPONSE_BYTES {
            return Err(MantaError::Driver(
                "ClickHouse response exceeded 128 MiB safety limit".into(),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, String)> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| MantaError::Driver("malformed HTTP response from ClickHouse".into()))?;
    let header_bytes = &raw[..split];
    let body_bytes = &raw[split + 4..];

    let header_text = String::from_utf8_lossy(header_bytes);
    let mut lines = header_text.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| MantaError::Driver("missing HTTP status line from ClickHouse".into()))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| {
            MantaError::Driver(format!("invalid HTTP status line from ClickHouse: {status_line}"))
        })?;

    let is_chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });

    let decoded = if is_chunked {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };

    Ok((status, String::from_utf8_lossy(&decoded).into_owned()))
}

fn decode_chunked(mut input: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") {
        let size_line = String::from_utf8_lossy(&input[..crlf]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16).map_err(|_| {
            MantaError::Driver(format!("invalid HTTP chunk size '{size_hex}'"))
        })?;
        input = &input[crlf + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size {
            return Err(MantaError::Driver("truncated HTTP chunked body".into()));
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    Ok(out)
}

fn parse_json_compact(body: &str, limit: Option<usize>, elapsed_ms: u64) -> Result<QueryResult> {
    let parsed: JsonCompactResponse = serde_json::from_str(body)
        .map_err(|e| MantaError::Driver(format!("failed to parse ClickHouse JSONCompact: {e}")))?;

    let columns: Vec<ColumnInfo> = parsed
        .meta
        .iter()
        .map(|m| ColumnInfo {
            name: m.name.clone(),
            data_type: m.data_type.clone(),
            nullable: m.data_type.starts_with("Nullable("),
            ..Default::default()
        })
        .collect();

    let total_rows = parsed.data.len();
    let truncated = limit.is_some_and(|l| total_rows > l);
    let take_n = limit.unwrap_or(total_rows);
    let rows: Vec<Vec<Value>> = parsed
        .data
        .into_iter()
        .take(take_n)
        .map(|row| {
            row.into_iter()
                .enumerate()
                .map(|(i, v)| {
                    let ty = parsed
                        .meta
                        .get(i)
                        .map(|m| m.data_type.as_str())
                        .unwrap_or("");
                    json_to_value(v, ty)
                })
                .collect()
        })
        .collect();

    Ok(QueryResult {
        columns,
        rows,
        rows_affected: 0,
        execution_time_ms: elapsed_ms,
        truncated,
        total_count: parsed.rows_before_limit_at_least,
        row_ids: Vec::new(),
    })
}

fn json_to_value(v: serde_json::Value, ch_type: &str) -> Value {
    match v {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Int(i)
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u)
                    .map(Value::Int)
                    .unwrap_or_else(|_| Value::Text(u.to_string()))
            } else if let Some(f) = n.as_f64() {
                Value::Float(f)
            } else {
                Value::Text(n.to_string())
            }
        }
        serde_json::Value::String(s) => {
            // ClickHouse serializes Int64/UInt64 as JSON strings to preserve precision.
            let inner = strip_nullable(ch_type);
            if matches!(inner, "Int64" | "UInt64")
                && let Ok(i) = s.parse::<i64>()
            {
                return Value::Int(i);
            }
            if inner == "Bool" {
                match s.as_str() {
                    "true" | "1" => return Value::Bool(true),
                    "false" | "0" => return Value::Bool(false),
                    _ => {}
                }
            }
            Value::Text(s)
        }
        other @ (serde_json::Value::Array(_) | serde_json::Value::Object(_)) => Value::Json(other),
    }
}

fn strip_nullable(ty: &str) -> &str {
    ty.strip_prefix("Nullable(")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(ty)
}

fn sanitize_header(s: &str) -> String {
    s.replace(['\r', '\n'], "")
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn sql_string_literal(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn value_to_ch_literal(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => if *b { "true" } else { "false" }.into(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => {
            if f.is_finite() {
                f.to_string()
            } else {
                "NULL".into()
            }
        }
        Value::Text(s) => sql_string_literal(s),
        Value::Bytes(b) => {
            let mut hex = String::with_capacity(b.len() * 2 + 12);
            hex.push_str("unhex('");
            for byte in b {
                hex.push_str(&format!("{byte:02x}"));
            }
            hex.push_str("')");
            hex
        }
        Value::Json(j) => sql_string_literal(&j.to_string()),
    }
}

#[async_trait]
impl DriverAdapter for ClickHouseDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::ClickHouse
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::Tabular,
            supports_schemas: false,
            supports_transactions: false,
            supports_explain: true,
            supports_cancel: false,
            supports_inline_edit: false,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let res = self
            .query_json_compact(
                &self.default_database,
                "SELECT name FROM system.databases ORDER BY name",
                None,
                Some(1),
            )
            .await?;
        Ok(res
            .rows
            .into_iter()
            .filter_map(|mut r| r.pop().map(|v| v.to_string()))
            .collect())
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let db_lit = sql_string_literal(database);
        let obj_filter = match object {
            Some(name) => format!(" AND name = {}", sql_string_literal(name)),
            None => String::new(),
        };
        let tables_sql = format!(
            "SELECT name, engine FROM system.tables WHERE database = {db_lit}{obj_filter} ORDER BY name"
        );
        let tables = self
            .query_json_compact(database, &tables_sql, None, Some(1))
            .await?;

        let cols_filter = match object {
            Some(name) => format!(" AND table = {}", sql_string_literal(name)),
            None => String::new(),
        };
        let cols_sql = format!(
            "SELECT table, name, type, default_kind, default_expression, is_in_primary_key \
             FROM system.columns WHERE database = {db_lit}{cols_filter} ORDER BY table, position"
        );
        let cols = self
            .query_json_compact(database, &cols_sql, None, Some(1))
            .await?;

        let mut by_table: std::collections::HashMap<String, Vec<ColumnInfo>> =
            std::collections::HashMap::new();
        for row in cols.rows {
            if row.len() < 6 {
                continue;
            }
            let table = row[0].to_string();
            let name = row[1].to_string();
            let data_type = row[2].to_string();
            let default_kind = row[3].to_string();
            let default_expr = row[4].to_string();
            let is_pk = matches!(row[5], Value::Int(1) | Value::Bool(true))
                || row[5].to_string() == "1";
            by_table.entry(table).or_default().push(ColumnInfo {
                name,
                nullable: data_type.starts_with("Nullable("),
                data_type,
                is_primary_key: is_pk,
                default_value: if default_expr.is_empty() {
                    None
                } else {
                    Some(default_expr)
                },
                is_generated: matches!(default_kind.as_str(), "MATERIALIZED" | "ALIAS"),
                ..Default::default()
            });
        }

        let mut objects = Vec::with_capacity(tables.rows.len());
        for row in tables.rows {
            if row.len() < 2 {
                continue;
            }
            let name = row[0].to_string();
            let engine_name = row[1].to_string();
            let kind = if engine_name.to_ascii_lowercase().contains("view") {
                "view".to_string()
            } else {
                "table".to_string()
            };
            objects.push(ObjectSchema {
                columns: by_table.remove(&name).unwrap_or_default(),
                name,
                schema: None,
                kind,
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            });
        }

        Ok(SchemaSummary {
            database: database.to_string(),
            objects,
        })
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        let (page_sql, count_sql) = build_page_sql(EngineKind::ClickHouse, &req);
        let mut page = self
            .query_json_compact(database, &page_sql, None, Some(1))
            .await?;
        if let Ok(cnt) = self
            .query_json_compact(database, &count_sql, None, Some(1))
            .await
            && let Some(first) = cnt.rows.first().and_then(|r| r.first())
        {
            page.total_count = match first {
                Value::Int(i) if *i >= 0 => Some(*i as u64),
                Value::Text(s) => s.parse::<u64>().ok(),
                _ => None,
            };
        }
        Ok(page)
    }

    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let classification = QueryClassifier::classify(EngineKind::ClickHouse, query);
        if classification.kind != StatementKind::Read || classification.statement_count != 1 {
            return Err(MantaError::QueryRejected(format!(
                "ClickHouse read-only execution rejected a non-read or multi-statement query: {}",
                classification.reason
            )));
        }
        self.query_json_compact(database, query.trim().trim_end_matches(';'), limit, Some(1))
            .await
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let start = Instant::now();
        let body = self
            .post_query(
                Some(database),
                statement.trim().trim_end_matches(';'),
                false,
                None,
            )
            .await?;
        let elapsed_ms = start.elapsed().as_millis() as u64;
        if body.trim().starts_with('{')
            && let Ok(parsed) = parse_json_compact(&body, None, elapsed_ms)
        {
            return Ok(parsed);
        }
        Ok(QueryResult {
            rows_affected: 0,
            execution_time_ms: elapsed_ms,
            ..Default::default()
        })
    }

    async fn apply_edits(&self, _database: &str, _table: &str, _edits: &[CellEdit]) -> Result<u64> {
        Err(MantaError::Unsupported(
            "ClickHouse does not support synchronous inline row UPDATE; run ALTER TABLE ... UPDATE in the Query editor".into(),
        ))
    }

    async fn apply_mutations(
        &self,
        database: &str,
        table: &str,
        mutations: &[RowMutation],
    ) -> Result<u64> {
        let mut applied = 0u64;
        for m in mutations {
            match m {
                RowMutation::Insert(ins) => {
                    let cols: Vec<String> = ins
                        .values
                        .iter()
                        .map(|(c, _)| quote_ident(EngineKind::ClickHouse, c))
                        .collect();
                    let vals: Vec<String> = ins
                        .values
                        .iter()
                        .map(|(_, v)| value_to_ch_literal(v))
                        .collect();
                    let sql = format!(
                        "INSERT INTO {} ({}) VALUES ({})",
                        quote_ident(EngineKind::ClickHouse, table),
                        cols.join(", "),
                        vals.join(", ")
                    );
                    self.execute_write(database, &sql).await?;
                    applied += 1;
                }
                RowMutation::Update(_) | RowMutation::Delete(_) => {
                    return Err(MantaError::Unsupported(
                        "ClickHouse inline UPDATE/DELETE mutations are unsupported; use ALTER TABLE mutations in SQL".into(),
                    ));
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_clickhouse() -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("").trim();

                    let (status, resp_body) = if body == "SELECT 1" {
                        (
                            "200 OK",
                            r#"{"meta":[{"name":"1","type":"UInt8"}],"data":[[1]]}"#.to_string(),
                        )
                    } else if body.contains("FROM system.databases") {
                        (
                            "200 OK",
                            r#"{"meta":[{"name":"name","type":"String"}],"data":[["analytics"],["default"]]}"#
                                .to_string(),
                        )
                    } else if body.contains("FROM system.tables") {
                        (
                            "200 OK",
                            r#"{"meta":[{"name":"name","type":"String"},{"name":"engine","type":"String"}],"data":[["events","MergeTree"]]}"#
                                .to_string(),
                        )
                    } else if body.contains("FROM system.columns") {
                        (
                            "200 OK",
                            r#"{"meta":[{"name":"table","type":"String"},{"name":"name","type":"String"},{"name":"type","type":"String"},{"name":"default_kind","type":"String"},{"name":"default_expression","type":"String"},{"name":"is_in_primary_key","type":"UInt8"}],"data":[["events","id","UInt64","","",1],["events","label","Nullable(String)","","",0]]}"#
                                .to_string(),
                        )
                    } else if body.starts_with("SELECT COUNT(*)") {
                        (
                            "200 OK",
                            r#"{"meta":[{"name":"count()","type":"UInt64"}],"data":[["2"]]}"#
                                .to_string(),
                        )
                    } else if body.starts_with("SELECT * FROM `events`") {
                        (
                            "200 OK",
                            r#"{"meta":[{"name":"id","type":"UInt64"},{"name":"label","type":"Nullable(String)"}],"data":[["10","click"],["11",null]]}"#
                                .to_string(),
                        )
                    } else if body.starts_with("INSERT INTO") {
                        ("200 OK", String::new())
                    } else {
                        ("400 Bad Request", "Syntax error".to_string())
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (port, handle)
    }

    #[tokio::test]
    async fn clickhouse_http_driver_end_to_end_against_mock() {
        let (port, handle) = spawn_mock_clickhouse().await;
        let mut cfg = ConnectionConfig::new(
            "ch-test",
            EngineKind::ClickHouse,
            manta_core::connection::EnvTag::Local,
        );
        cfg.host = Some("127.0.0.1".into());
        cfg.port = Some(port);
        cfg.default_database = Some("analytics".into());
        cfg.username = Some("default".into());
        let ssh = Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-ch-test-kh"),
        ));
        let drv = ClickHouseDriver::connect(&cfg, &ResolvedSecrets::default(), ssh)
            .await
            .unwrap();

        assert_eq!(drv.engine(), EngineKind::ClickHouse);
        assert_eq!(drv.list_databases().await.unwrap(), vec!["analytics", "default"]);

        let schema = drv.get_schema("analytics", None).await.unwrap();
        assert_eq!(schema.objects.len(), 1);
        assert_eq!(schema.objects[0].name, "events");
        assert_eq!(schema.objects[0].columns.len(), 2);
        assert!(schema.objects[0].columns[0].is_primary_key);
        assert!(schema.objects[0].columns[1].nullable);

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
        assert_eq!(page.rows[0], vec![Value::Int(10), Value::Text("click".into())]);
        assert_eq!(page.rows[1], vec![Value::Int(11), Value::Null]);

        let err = drv.execute_read("analytics", "BAD SQL", None).await;
        assert!(err.is_err());

        let rej_write = drv
            .execute_read("analytics", "INSERT INTO events VALUES (1, 'x')", None)
            .await
            .unwrap_err();
        assert!(
            matches!(rej_write, MantaError::QueryRejected(_)),
            "expected QueryRejected for INSERT, got {rej_write:?}"
        );

        let rej_outfile = drv
            .execute_read("analytics", "SELECT 1 INTO OUTFILE '/tmp/blocked'", None)
            .await
            .unwrap_err();
        assert!(
            matches!(rej_outfile, MantaError::QueryRejected(_)),
            "expected QueryRejected for INTO OUTFILE, got {rej_outfile:?}"
        );

        handle.abort();
    }

    #[test]
    fn decode_chunked_handles_multiple_chunks() {
        let body = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(body).unwrap(), b"hello world");
    }
}
