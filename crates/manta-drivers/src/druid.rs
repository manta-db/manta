//! Apache Druid HTTP SQL driver (`POST /druid/v2/sql` + `DELETE /druid/v2/sql/<sqlQueryId>`),
//! with optional SSH/SOCKS5/command tunnel, rustls TLS (`ring`), and cancel-on-drop.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{
    ConnectionConfig, EngineKind, EngineOptions, HttpAuthMode, ResolvedSecrets,
};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, FailedStatement,
    ImportBatchMsg, ObjectSchema, PageRequest, QueryResult, ReadBatch, ReadSource, RowImportOutcome,
    RowImportPlan, RowImportProgress, RowMutation, SchemaSummary, ScriptRunResult,
    ScriptStatementOutcome, SqlChunk, SqlImportOutcome, SqlImportProgress, SqlStreamMsg, Value,
    script_sql_preview,
};
use manta_core::{MantaError, Result};
use reqwest::header::{ACCEPT, HeaderValue};
use reqwest::{RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};

use crate::http::{AsyncCancelGuard, HttpResponse, MantaHttpClient};
use crate::sql_util::{build_select_sql_in, quote_ident};
use crate::ssh::{ActiveTunnel, SshTunnelManager};

const DEFAULT_DRUID_PORT: u16 = 8888;
const DEFAULT_DRUID_DATABASE: &str = "druid";
const MAX_ERROR_SNIPPET_CHARS: usize = 400;

#[derive(Clone)]
enum DruidAuth {
    None,
    Basic { username: String, password: String },
    Bearer { token: String },
}

impl fmt::Debug for DruidAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Basic { username, .. } => f
                .debug_struct("Basic")
                .field("username", username)
                .field("password", &"<redacted>")
                .finish(),
            Self::Bearer { .. } => f
                .debug_struct("Bearer")
                .field("token", &"<redacted>")
                .finish(),
        }
    }
}

impl DruidAuth {
    fn resolve(
        auth_mode: HttpAuthMode,
        username: Option<&str>,
        secrets: &ResolvedSecrets,
    ) -> Result<Self> {
        let token = secrets
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let password = secrets.password.as_deref().filter(|s| !s.is_empty());
        let clean_user = username.map(str::trim).unwrap_or("");

        match auth_mode {
            HttpAuthMode::BearerToken => {
                let raw = token
                    .or_else(|| password.map(str::trim).filter(|s| !s.is_empty()))
                    .ok_or_else(|| {
                        MantaError::Auth(
                            "Druid BearerToken authentication requires an access token".into(),
                        )
                    })?;
                validate_bearer_token(raw)?;
                Ok(Self::Bearer {
                    token: raw.to_string(),
                })
            }
            HttpAuthMode::Basic => {
                let pw = password.ok_or_else(|| {
                    MantaError::Auth("Druid Basic authentication requires a password".into())
                })?;
                validate_basic_credentials(clean_user, pw)?;
                Ok(Self::Basic {
                    username: clean_user.to_string(),
                    password: pw.to_string(),
                })
            }
            HttpAuthMode::None => {
                if let Some(raw) = token {
                    validate_bearer_token(raw)?;
                    Ok(Self::Bearer {
                        token: raw.to_string(),
                    })
                } else if let Some(pw) = password {
                    validate_basic_credentials(clean_user, pw)?;
                    Ok(Self::Basic {
                        username: clean_user.to_string(),
                        password: pw.to_string(),
                    })
                } else {
                    Ok(Self::None)
                }
            }
        }
    }

    fn apply(&self, req: RequestBuilder) -> RequestBuilder {
        match self {
            Self::None => req,
            Self::Basic { username, password } => req.basic_auth(username, Some(password)),
            Self::Bearer { token } => req.bearer_auth(token),
        }
    }
}

fn validate_bearer_token(token: &str) -> Result<()> {
    if token.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MantaError::Auth(
            "Druid bearer token contains invalid control characters".into(),
        ));
    }
    HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
        MantaError::Auth("Druid bearer token cannot be encoded in Authorization header".into())
    })?;
    Ok(())
}

fn validate_basic_credentials(username: &str, password: &str) -> Result<()> {
    if username.contains(':') || username.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MantaError::Auth(
            "Druid username contains invalid characters for Basic authentication".into(),
        ));
    }
    if password.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(MantaError::Auth(
            "Druid password contains invalid control characters".into(),
        ));
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DruidSqlRequest<'a> {
    query: &'a str,
    result_format: &'static str,
    header: bool,
    sql_types_header: bool,
    context: DruidQueryContext<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DruidQueryContext<'a> {
    sql_query_id: &'a str,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DruidErrorResponse {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_message: Option<String>,
    #[serde(default)]
    error_class: Option<String>,
    #[serde(default)]
    error_code: Option<String>,
}

impl DruidErrorResponse {
    fn has_any_field(&self) -> bool {
        self.error.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self
                .error_message
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .error_class
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .error_code
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }
}

type ActiveQueryMap = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

#[derive(Clone)]
struct DruidClient {
    http: Arc<MantaHttpClient>,
    auth: DruidAuth,
    active_queries: ActiveQueryMap,
    cancels_fired: Arc<AtomicU64>,
}

impl DruidClient {
    fn make_cancel_guard(
        &self,
        query_id: String,
        cancelled_or_done: Arc<AtomicBool>,
    ) -> AsyncCancelGuard {
        let http = self.http.clone();
        let auth = self.auth.clone();
        let active_queries = self.active_queries.clone();
        let cancels_fired = self.cancels_fired.clone();

        AsyncCancelGuard::new(move || async move {
            {
                let mut map = active_queries.lock().unwrap_or_else(|e| e.into_inner());
                map.remove(&query_id);
            }
            if !cancelled_or_done.swap(true, Ordering::SeqCst) {
                send_delete_with(&http, &auth, &query_id, &cancels_fired).await;
            }
        })
    }

    async fn execute_sql(&self, sql: &str, limit: Option<usize>) -> Result<QueryResult> {
        let start = Instant::now();
        let query_id = uuid::Uuid::new_v4().to_string();
        let cancelled_or_done = Arc::new(AtomicBool::new(false));

        // Register in active_queries and arm AsyncCancelGuard BEFORE awaiting POST
        // so dropping the future or calling cancel()/close() issues DELETE /druid/v2/sql/<id>.
        {
            let mut map = self
                .active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.insert(query_id.clone(), cancelled_or_done.clone());
        }
        let mut guard = self.make_cancel_guard(query_id.clone(), cancelled_or_done.clone());

        let payload = DruidSqlRequest {
            query: sql,
            result_format: "array",
            header: true,
            sql_types_header: true,
            context: DruidQueryContext {
                sql_query_id: &query_id,
            },
        };
        let req = self
            .auth
            .apply(self.http.client().post(self.http.url("/druid/v2/sql")))
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .json(&payload);

        let resp_res = self.http.send_bounded(req, false).await;

        cancelled_or_done.store(true, Ordering::SeqCst);
        {
            let mut map = self
                .active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.remove(&query_id);
        }
        guard.finish();

        let resp = resp_res?;
        decode_druid_response(resp, limit, start.elapsed().as_millis() as u64)
    }

    async fn cancel_query(&self, query_id: &str) -> Result<()> {
        let flag = {
            let mut map = self
                .active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.remove(query_id)
        };
        if let Some(flag) = flag {
            if !flag.swap(true, Ordering::SeqCst) {
                send_delete_with(&self.http, &self.auth, query_id, &self.cancels_fired).await;
            }
            Ok(())
        } else {
            Err(MantaError::Driver(format!(
                "no active Druid query with id '{query_id}'"
            )))
        }
    }

    async fn cancel_all(&self) {
        let entries: Vec<(String, Arc<AtomicBool>)> = {
            let mut map = self
                .active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.drain().collect()
        };
        for (query_id, flag) in entries {
            if !flag.swap(true, Ordering::SeqCst) {
                send_delete_with(&self.http, &self.auth, &query_id, &self.cancels_fired).await;
            }
        }
    }
}

async fn send_delete_with(
    http: &MantaHttpClient,
    auth: &DruidAuth,
    query_id: &str,
    cancels_fired: &AtomicU64,
) {
    cancels_fired.fetch_add(1, Ordering::SeqCst);
    let url = http.url(&format!("/druid/v2/sql/{query_id}"));
    let req = auth
        .apply(http.client().delete(url))
        .header(ACCEPT, HeaderValue::from_static("application/json"));
    let _ = http.send_bounded(req, true).await;
}

fn decode_druid_response(
    resp: HttpResponse,
    limit: Option<usize>,
    elapsed_ms: u64,
) -> Result<QueryResult> {
    if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        let detail = resp
            .json::<DruidErrorResponse>()
            .ok()
            .filter(DruidErrorResponse::has_any_field)
            .and_then(|e| {
                e.error_message
                    .as_deref()
                    .or(e.error.as_deref())
                    .map(sanitize_snippet)
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| sanitize_snippet(&resp.text_lossy()));
        let msg = if detail.is_empty() {
            format!("Druid authentication failed (HTTP {})", resp.status.as_u16())
        } else {
            format!(
                "Druid authentication failed (HTTP {}: {detail})",
                resp.status.as_u16()
            )
        };
        return Err(MantaError::Auth(msg));
    }

    if !resp.is_success() {
        if let Ok(err) = resp.json::<DruidErrorResponse>()
            && err.has_any_field()
        {
            return Err(format_druid_error(&err, Some(resp.status)));
        }
        let snippet = sanitize_snippet(&resp.text_lossy());
        return Err(MantaError::Driver(format!(
            "Druid HTTP {}: {}",
            resp.status.as_u16(),
            if snippet.is_empty() {
                "empty error response".to_string()
            } else {
                snippet
            }
        )));
    }

    if resp.body.trim_ascii().is_empty() {
        return Ok(QueryResult {
            execution_time_ms: elapsed_ms,
            ..Default::default()
        });
    }

    let val: serde_json::Value = resp.json()?;
    match val {
        serde_json::Value::Object(_) => {
            if let Ok(err) = serde_json::from_value::<DruidErrorResponse>(val)
                && err.has_any_field()
            {
                return Err(format_druid_error(&err, Some(resp.status)));
            }
            Err(MantaError::Driver(
                "unexpected JSON object in Druid SQL array response".into(),
            ))
        }
        serde_json::Value::Array(mut rows_json) => {
            if rows_json.is_empty() {
                return Ok(QueryResult {
                    execution_time_ms: elapsed_ms,
                    ..Default::default()
                });
            }

            let names = extract_string_row(&rows_json[0], "column names", false)?;
            if rows_json.len() == 1 {
                let columns = names
                    .into_iter()
                    .map(|name| ColumnInfo {
                        name,
                        data_type: String::new(),
                        nullable: true,
                        ..Default::default()
                    })
                    .collect();
                return Ok(QueryResult {
                    columns,
                    rows: Vec::new(),
                    rows_affected: 0,
                    execution_time_ms: elapsed_ms,
                    truncated: false,
                    total_count: None,
                    row_ids: Vec::new(),
                });
            }

            let types = extract_string_row(&rows_json[1], "SQL types", true)?;
            let columns: Vec<ColumnInfo> = names
                .into_iter()
                .enumerate()
                .map(|(i, name)| ColumnInfo {
                    name,
                    data_type: types.get(i).cloned().unwrap_or_default(),
                    nullable: true,
                    ..Default::default()
                })
                .collect();

            let data_len = rows_json.len() - 2;
            let cap = limit.map_or(data_len, |l| l.min(data_len));
            let mut rows = Vec::with_capacity(cap);
            let mut truncated = false;

            for raw_row in rows_json.drain(2..) {
                if limit.is_some_and(|l| rows.len() >= l) {
                    truncated = true;
                    break;
                }
                let serde_json::Value::Array(cells) = raw_row else {
                    return Err(MantaError::Driver(
                        "expected JSON array for Druid data row".into(),
                    ));
                };
                rows.push(decode_druid_row(&columns, cells));
            }

            Ok(QueryResult {
                columns,
                rows,
                rows_affected: 0,
                execution_time_ms: elapsed_ms,
                truncated,
                total_count: None,
                row_ids: Vec::new(),
            })
        }
        _ => Err(MantaError::Driver(
            "expected JSON array in Druid SQL response".into(),
        )),
    }
}

fn extract_string_row(
    row: &serde_json::Value,
    label: &str,
    allow_null_as_empty: bool,
) -> Result<Vec<String>> {
    let serde_json::Value::Array(cells) = row else {
        return Err(MantaError::Driver(format!(
            "expected JSON array for Druid {label} header row"
        )));
    };
    Ok(cells
        .iter()
        .enumerate()
        .map(|(i, cell)| match cell {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Null if allow_null_as_empty => String::new(),
            serde_json::Value::Null => format!("col_{i}"),
            other => other.to_string(),
        })
        .collect())
}

fn decode_druid_row(columns: &[ColumnInfo], cells: Vec<serde_json::Value>) -> Vec<Value> {
    cells
        .into_iter()
        .enumerate()
        .map(|(i, cell)| {
            let ty = columns.get(i).map(|c| c.data_type.as_str()).unwrap_or("");
            decode_druid_value(cell, ty)
        })
        .collect()
}

fn decode_druid_value(cell: serde_json::Value, sql_type: &str) -> Value {
    if matches!(cell, serde_json::Value::Null) {
        return Value::Null;
    }

    let norm = sql_type.trim().to_ascii_lowercase();
    let base = norm.split(['(', '<']).next().unwrap_or(&norm).trim();

    match base {
        "boolean" | "bool" => match cell {
            serde_json::Value::Bool(b) => Value::Bool(b),
            serde_json::Value::Number(n) => match n.as_i64() {
                Some(1) => Value::Bool(true),
                Some(0) => Value::Bool(false),
                _ => Value::Text(n.to_string()),
            },
            serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "t" | "1" => Value::Bool(true),
                "false" | "f" | "0" => Value::Bool(false),
                _ => Value::Text(s),
            },
            other => Value::Text(other.to_string()),
        },
        "bigint" | "integer" | "int" | "smallint" | "tinyint" => match cell {
            serde_json::Value::Number(n) => n
                .as_i64()
                .map(Value::Int)
                .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()).map(Value::Int))
                .unwrap_or_else(|| Value::Text(n.to_string())),
            serde_json::Value::String(s) => s
                .trim()
                .parse::<i64>()
                .map(Value::Int)
                .unwrap_or(Value::Text(s)),
            other => Value::Text(other.to_string()),
        },
        "double" | "double precision" | "float" | "real" => match cell {
            serde_json::Value::Number(n) => n
                .as_f64()
                .map(Value::Float)
                .unwrap_or_else(|| Value::Text(n.to_string())),
            serde_json::Value::String(s) => s
                .trim()
                .parse::<f64>()
                .map(Value::Float)
                .unwrap_or(Value::Text(s)),
            other => Value::Text(other.to_string()),
        },
        "decimal" | "numeric" | "varchar" | "char" | "character varying" | "character"
        | "string" | "timestamp" | "timestamp with local time zone" | "date" | "time" => {
            json_fallback_text(cell)
        }
        b if b == "json"
            || b == "other"
            || b == "complex"
            || b == "array"
            || b.ends_with(" array")
            || b == "map"
            || b == "row"
            || b == "struct"
            || b == "multiset" =>
        {
            decode_complex_or_json(cell)
        }
        _ => {
            if norm.starts_with("timestamp") {
                return json_fallback_text(cell);
            }
            decode_untyped_json(cell)
        }
    }
}

fn json_fallback_text(cell: serde_json::Value) -> Value {
    match cell {
        serde_json::Value::String(s) => Value::Text(s),
        serde_json::Value::Number(n) => Value::Text(n.to_string()),
        serde_json::Value::Bool(b) => Value::Text(b.to_string()),
        other => Value::Text(other.to_string()),
    }
}

fn decode_complex_or_json(cell: serde_json::Value) -> Value {
    match cell {
        other @ (serde_json::Value::Array(_) | serde_json::Value::Object(_)) => Value::Json(other),
        serde_json::Value::String(s) => {
            let trimmed = s.trim_start();
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(parsed @ (serde_json::Value::Array(_) | serde_json::Value::Object(_))) =
                    serde_json::from_str::<serde_json::Value>(&s)
            {
                Value::Json(parsed)
            } else {
                Value::Text(s)
            }
        }
        other => Value::Text(other.to_string()),
    }
}

fn decode_untyped_json(cell: serde_json::Value) -> Value {
    match cell {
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
        serde_json::Value::String(s) => Value::Text(s),
        other @ (serde_json::Value::Array(_) | serde_json::Value::Object(_)) => Value::Json(other),
    }
}

fn format_druid_error(err: &DruidErrorResponse, status: Option<StatusCode>) -> MantaError {
    let err_tag = err
        .error
        .as_deref()
        .map(sanitize_snippet)
        .filter(|s| !s.is_empty());
    let code_tag = err
        .error_code
        .as_deref()
        .map(sanitize_snippet)
        .filter(|s| !s.is_empty());
    let class_tag = err
        .error_class
        .as_deref()
        .map(sanitize_snippet)
        .filter(|s| !s.is_empty());

    let mut meta_parts = Vec::new();
    if let Some(e) = &err_tag {
        meta_parts.push(e.as_str());
    }
    if let Some(c) = &code_tag {
        meta_parts.push(c.as_str());
    }
    if let Some(cls) = &class_tag {
        meta_parts.push(cls.as_str());
    }

    let meta = if meta_parts.is_empty() {
        status
            .map(|s| format!(" (HTTP {})", s.as_u16()))
            .unwrap_or_default()
    } else {
        format!(" ({})", meta_parts.join(" / "))
    };

    let msg = err
        .error_message
        .as_deref()
        .map(sanitize_snippet)
        .filter(|s| !s.is_empty())
        .or(err_tag)
        .unwrap_or_else(|| "query failed".to_string());

    MantaError::Driver(format!("Druid{meta}: {msg}"))
}

fn sanitize_snippet(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars().take(MAX_ERROR_SNIPPET_CHARS) {
        out.push(if ch.is_control() { ' ' } else { ch });
    }
    let trimmed = out.trim().to_string();
    if raw.chars().count() > MAX_ERROR_SNIPPET_CHARS {
        format!("{trimmed}…")
    } else {
        trimmed
    }
}

fn extract_druid_auth_mode(cfg: &ConnectionConfig) -> HttpAuthMode {
    match cfg.engine_options.as_ref() {
        Some(EngineOptions::Druid { auth_mode }) => *auth_mode,
        Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::Redshift { .. }
            | EngineOptions::TrinoPresto { .. }
            | EngineOptions::Pinot { .. }
            | EngineOptions::Snowflake { .. }
            | EngineOptions::BigQuery { .. }
            | EngineOptions::Databricks { .. }
            | EngineOptions::Athena { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        )
        | None => HttpAuthMode::None,
    }
}

fn escape_druid_sql_literal(s: &str) -> Result<String> {
    if s.contains('\0') {
        return Err(MantaError::QueryRejected(
            "Druid SQL string literal cannot contain NUL bytes".into(),
        ));
    }
    Ok(format!("'{}'", s.replace('\'', "''")))
}

fn parse_nullable_cell(val: &Value) -> bool {
    match val {
        Value::Bool(b) => *b,
        Value::Text(s) => {
            let t = s.trim();
            !t.eq_ignore_ascii_case("NO") && !t.eq_ignore_ascii_case("false") && t != "0"
        }
        _ => true,
    }
}

fn map_table_kind(raw: &str) -> String {
    let upper = raw.trim().to_ascii_uppercase();
    if upper == "MATERIALIZED VIEW" {
        "materialized view".to_string()
    } else if upper.contains("VIEW") {
        "view".to_string()
    } else {
        "table".to_string()
    }
}

/// HTTP SQL driver adapter for [`EngineKind::Druid`].
pub struct DruidDriver {
    client: DruidClient,
    username: Option<String>,
    default_database: String,
    tunnel: Mutex<Option<ActiveTunnel>>,
    closed: AtomicBool,
}

impl fmt::Debug for DruidDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DruidDriver")
            .field("base_url", &self.client.http.base_url())
            .field("username", &self.username)
            .field("auth", &self.client.auth)
            .field("default_database", &self.default_database)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish()
    }
}

impl DruidDriver {
    /// Connects to an Apache Druid router/broker, opening any configured tunnel and verifying
    /// reachability and credentials with `SELECT 1`.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        if cfg.engine != EngineKind::Druid {
            return Err(MantaError::Unsupported(format!(
                "DruidDriver does not handle engine {:?}",
                cfg.engine
            )));
        }

        let spec = cfg.engine.spec();
        let host = cfg
            .host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(spec.default_host)
            .unwrap_or("127.0.0.1")
            .to_string();
        let port = cfg.port.or(spec.default_port).unwrap_or(DEFAULT_DRUID_PORT);

        let username = cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let auth_mode = extract_druid_auth_mode(cfg);
        let auth = DruidAuth::resolve(auth_mode, username.as_deref(), secrets)?;

        let default_database = cfg
            .default_database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(spec.implicit_default_database)
            .unwrap_or(DEFAULT_DRUID_DATABASE)
            .to_string();

        let tunnel = ssh.open_for_connection(cfg, secrets, &host, port).await?;
        let tunnel_port = tunnel.as_ref().map(ActiveTunnel::local_port);
        let http = Arc::new(MantaHttpClient::from_config_with_tunnel_port(
            cfg,
            secrets,
            &host,
            port,
            tunnel_port,
        )?);

        let driver = Self::from_parts(http, auth, username, default_database, tunnel);
        driver.ping().await?;
        Ok(driver)
    }

    fn from_parts(
        http: Arc<MantaHttpClient>,
        auth: DruidAuth,
        username: Option<String>,
        default_database: String,
        tunnel: Option<ActiveTunnel>,
    ) -> Self {
        Self {
            client: DruidClient {
                http,
                auth,
                active_queries: Arc::new(Mutex::new(HashMap::new())),
                cancels_fired: Arc::new(AtomicU64::new(0)),
            },
            username,
            default_database,
            tunnel: Mutex::new(tunnel),
            closed: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    fn from_http_client_for_test(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        http: Arc<MantaHttpClient>,
    ) -> Result<Self> {
        let username = cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let auth = DruidAuth::resolve(extract_druid_auth_mode(cfg), username.as_deref(), secrets)?;
        let default_database = cfg
            .default_database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.engine.spec().implicit_default_database)
            .unwrap_or(DEFAULT_DRUID_DATABASE)
            .to_string();
        Ok(Self::from_parts(http, auth, username, default_database, None))
    }

    /// Executes a lightweight `SELECT 1` liveness check.
    pub async fn ping(&self) -> Result<()> {
        self.ensure_open()?;
        self.client.execute_sql("SELECT 1", Some(1)).await?;
        Ok(())
    }

    /// Explicitly cancels an active tracked query by its `sqlQueryId`.
    pub async fn cancel_query(&self, query_id: &str) -> Result<()> {
        self.client.cancel_query(query_id).await
    }

    /// Cancels all currently active tracked queries.
    pub async fn cancel(&self) -> Result<()> {
        self.client.cancel_all().await;
        Ok(())
    }

    /// Number of server-side `DELETE /druid/v2/sql/<sqlQueryId>` cancellations fired.
    #[doc(hidden)]
    pub fn cancels_fired(&self) -> u64 {
        self.client.cancels_fired.load(Ordering::SeqCst)
    }

    fn ensure_open(&self) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(MantaError::Connection("connection is closed".into()));
        }
        Ok(())
    }

    fn validate_read_query(&self, sql: &str) -> Result<()> {
        let classification = QueryClassifier::classify(EngineKind::Druid, sql);
        if classification.kind != StatementKind::Read || classification.statement_count != 1 {
            return Err(MantaError::QueryRejected(format!(
                "Druid read-only execution rejected a non-read or multi-statement query: {}",
                classification.reason
            )));
        }
        Ok(())
    }

    fn prepare_statement_sql(sql: &str) -> Result<&str> {
        let clean = sql.trim().trim_end_matches(';').trim_end();
        if clean.is_empty() {
            return Err(MantaError::QueryRejected(
                "SQL statement cannot be empty".into(),
            ));
        }
        Ok(clean)
    }

    async fn run_read_internal(&self, sql: &str, limit: Option<usize>) -> Result<QueryResult> {
        self.ensure_open()?;
        self.validate_read_query(sql)?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.client.execute_sql(clean, limit).await
    }

    async fn run_write_internal(&self, sql: &str) -> Result<QueryResult> {
        self.ensure_open()?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.client.execute_sql(clean, None).await
    }
}

#[async_trait]
impl DriverAdapter for DruidDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::Druid
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::Tabular,
            supports_schemas: false,
            supports_transactions: false,
            supports_explain: true,
            supports_cancel: true,
            supports_inline_edit: false,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let res = self
            .run_read_internal(
                "SELECT SCHEMA_NAME FROM INFORMATION_SCHEMA.SCHEMATA ORDER BY SCHEMA_NAME",
                None,
            )
            .await?;
        let mut dbs: Vec<String> = res
            .rows
            .into_iter()
            .filter_map(|row| row.into_iter().next())
            .filter_map(|v| match v {
                Value::Null => None,
                other => {
                    let s = other.to_string();
                    let trimmed = s.trim();
                    if trimmed.is_empty()
                        || trimmed.eq_ignore_ascii_case("INFORMATION_SCHEMA")
                        || trimmed.eq_ignore_ascii_case("sys")
                        || trimmed.eq_ignore_ascii_case("lookup")
                    {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                }
            })
            .collect();
        if dbs.is_empty() {
            dbs.push(DEFAULT_DRUID_DATABASE.to_string());
        }
        Ok(dbs)
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        self.ensure_open()?;
        let db = if database.trim().is_empty() {
            self.default_database.as_str()
        } else {
            database.trim()
        };
        let db_lit = escape_druid_sql_literal(db)?;
        let obj_pred = match object {
            Some(obj) => format!(" AND TABLE_NAME = {}", escape_druid_sql_literal(obj)?),
            None => String::new(),
        };

        let tables_sql = format!(
            "SELECT TABLE_NAME, TABLE_TYPE FROM INFORMATION_SCHEMA.TABLES \
             WHERE TABLE_SCHEMA = {db_lit}{obj_pred} ORDER BY TABLE_NAME"
        );
        let cols_sql = format!(
            "SELECT TABLE_NAME, COLUMN_NAME, DATA_TYPE, IS_NULLABLE, COLUMN_DEFAULT \
             FROM INFORMATION_SCHEMA.COLUMNS \
             WHERE TABLE_SCHEMA = {db_lit}{obj_pred} ORDER BY TABLE_NAME, ORDINAL_POSITION"
        );

        let (tables_res, cols_res) = tokio::try_join!(
            self.run_read_internal(&tables_sql, None),
            self.run_read_internal(&cols_sql, None),
        )?;

        let mut cols_by_table: HashMap<String, Vec<ColumnInfo>> = HashMap::new();
        for row in cols_res.rows {
            if row.len() < 4 || matches!(row[0], Value::Null) {
                continue;
            }
            let table_name = row[0].to_string();
            let col_name = row[1].to_string();
            let data_type = row[2].to_string();
            let nullable = parse_nullable_cell(&row[3]);
            let default_value = row.get(4).and_then(|v| match v {
                Value::Null => None,
                other => {
                    let s = other.to_string();
                    (!s.trim().is_empty()).then_some(s)
                }
            });
            cols_by_table
                .entry(table_name)
                .or_default()
                .push(ColumnInfo {
                    name: col_name,
                    data_type,
                    nullable,
                    default_value,
                    ..Default::default()
                });
        }

        let mut objects = Vec::with_capacity(tables_res.rows.len());
        for row in tables_res.rows {
            if row.len() < 2 || matches!(row[0], Value::Null) {
                continue;
            }
            let table_name = row[0].to_string();
            let table_type = row[1].to_string();
            let columns = cols_by_table.remove(&table_name).unwrap_or_default();
            objects.push(ObjectSchema {
                name: table_name,
                schema: None,
                kind: map_table_kind(&table_type),
                columns,
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            });
        }

        if let Some(o) = object
            && objects.is_empty()
        {
            return Err(MantaError::Driver(format!("object not found: {o}")));
        }

        Ok(SchemaSummary {
            database: db.to_string(),
            objects,
        })
    }

    async fn fetch_page(&self, _database: &str, req: PageRequest) -> Result<QueryResult> {
        self.ensure_open()?;
        let select_sql = build_select_sql_in(
            EngineKind::Druid,
            None,
            &req.object,
            req.filter.as_deref(),
            &req.sort,
        );
        let mut count_sql = format!(
            "SELECT COUNT(*) FROM {}",
            quote_ident(EngineKind::Druid, &req.object)
        );
        if let Some(filter) = req.filter.as_deref().filter(|f| !f.trim().is_empty()) {
            count_sql.push_str(&format!(" WHERE ({filter})"));
        }

        // Validate both statements locally before adding pagination or stripping trailing ';'.
        self.validate_read_query(&select_sql)?;
        self.validate_read_query(&count_sql)?;

        let page_sql = if req.offset == 0 {
            format!("{select_sql} LIMIT {}", req.limit)
        } else {
            format!("{select_sql} LIMIT {} OFFSET {}", req.limit, req.offset)
        };
        let clean_page_sql = Self::prepare_statement_sql(&page_sql)?;
        let clean_count_sql = Self::prepare_statement_sql(&count_sql)?;

        let mut page = self.client.execute_sql(clean_page_sql, None).await?;
        if let Ok(cnt) = self.client.execute_sql(clean_count_sql, Some(1)).await
            && let Some(first) = cnt.rows.first().and_then(|r| r.first())
        {
            page.total_count = match first {
                Value::Int(i) if *i >= 0 => Some(*i as u64),
                Value::Float(f) if *f >= 0.0 && f.is_finite() => Some(*f as u64),
                Value::Text(s) => s.trim().parse::<u64>().ok(),
                _ => None,
            };
        }
        Ok(page)
    }

    async fn execute_read(
        &self,
        _database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        self.run_read_internal(query, limit).await
    }

    async fn stream_read(
        &self,
        _database: &str,
        source: ReadSource,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        self.ensure_open()?;
        let sql = match source {
            ReadSource::Query(sql) => sql,
            ReadSource::Object {
                object,
                filter,
                sort,
            } => build_select_sql_in(
                EngineKind::Druid,
                None,
                &object,
                filter.as_deref(),
                &sort,
            ),
        };
        self.validate_read_query(&sql)?;
        let clean = Self::prepare_statement_sql(&sql)?;

        // Armed with AsyncCancelGuard during POST; disarms once POST completes.
        let result = self.client.execute_sql(clean, None).await?;

        if tx.send(ReadBatch::Columns(result.columns)).await.is_err() {
            return Ok(0);
        }
        let chunk_size = batch.max(1);
        let mut sent = 0u64;
        let mut iter = result.rows.into_iter();
        loop {
            let chunk: Vec<Vec<Value>> = iter.by_ref().take(chunk_size).collect();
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

    async fn execute_write(&self, _database: &str, statement: &str) -> Result<QueryResult> {
        self.run_write_internal(statement).await
    }

    async fn apply_edits(&self, _database: &str, _table: &str, _edits: &[CellEdit]) -> Result<u64> {
        Err(MantaError::Unsupported(
            "Druid does not support inline cell editing; use ingestion or MSQ SQL in the Query editor instead".into(),
        ))
    }

    async fn apply_mutations(
        &self,
        _database: &str,
        _table: &str,
        _mutations: &[RowMutation],
    ) -> Result<u64> {
        Err(MantaError::Unsupported(
            "Druid does not support row mutations; use ingestion or MSQ SQL in the Query editor instead".into(),
        ))
    }

    async fn import_rows(
        &self,
        _database: &str,
        _plan: RowImportPlan,
        _rx: tokio::sync::mpsc::Receiver<ImportBatchMsg>,
        _progress_tx: tokio::sync::mpsc::Sender<RowImportProgress>,
    ) -> Result<RowImportOutcome> {
        Err(MantaError::Unsupported(
            "Druid does not support streaming OLTP row import; use batch ingestion or MSQ INSERT/REPLACE".into(),
        ))
    }

    async fn import_sql(
        &self,
        _database: &str,
        single_transaction: bool,
        continue_on_error: bool,
        mut rx: tokio::sync::mpsc::Receiver<SqlStreamMsg>,
        progress_tx: tokio::sync::mpsc::Sender<SqlImportProgress>,
    ) -> Result<SqlImportOutcome> {
        self.ensure_open()?;
        if single_transaction {
            return Err(MantaError::Unsupported(
                "Druid does not support single-transaction SQL import".into(),
            ));
        }

        let mut executed = 0u64;
        let mut failed_count = 0u64;

        loop {
            match rx.recv().await {
                None => return Err(MantaError::Cancelled),
                Some(SqlStreamMsg::Finish) => {
                    return Ok(SqlImportOutcome {
                        executed,
                        failed_count,
                        rolled_back: false,
                        fatal_error: None,
                    });
                }
                Some(SqlStreamMsg::Statement(SqlChunk { index, line, sql })) => {
                    let exec_res = self.run_write_internal(&sql).await;
                    match exec_res {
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
                                return Err(MantaError::Cancelled);
                            }
                        }
                        Err(e) => {
                            failed_count += 1;
                            let failed = FailedStatement {
                                index,
                                line,
                                snippet: script_sql_preview(&sql),
                                error: e.to_string(),
                            };
                            if continue_on_error {
                                if progress_tx
                                    .send(SqlImportProgress {
                                        executed: 0,
                                        failed: Some(failed),
                                    })
                                    .await
                                    .is_err()
                                {
                                    return Err(MantaError::Cancelled);
                                }
                            } else {
                                return Ok(SqlImportOutcome {
                                    executed,
                                    failed_count,
                                    rolled_back: false,
                                    fatal_error: Some(failed),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    async fn execute_script(
        &self,
        _database: &str,
        statements: &[String],
        wrap_tx: bool,
        row_limit: Option<usize>,
    ) -> Result<ScriptRunResult> {
        self.ensure_open()?;
        if wrap_tx {
            return Err(MantaError::Unsupported(
                "Druid does not support transactional script execution".into(),
            ));
        }
        if statements.is_empty() {
            return Ok(ScriptRunResult::default());
        }

        let start = Instant::now();
        let mut executed = 0u64;
        let mut total_rows_affected = 0u64;
        let mut last_result: Option<QueryResult> = None;
        let mut outcomes = Vec::new();

        for (idx, raw_sql) in statements.iter().enumerate() {
            let clean = raw_sql.trim().trim_end_matches(';').trim_end();
            if clean.is_empty() {
                continue;
            }
            let stmt_num = idx + 1;
            let stmt_start = Instant::now();
            let res = self
                .client
                .execute_sql(clean, row_limit)
                .await
                .map_err(|e| MantaError::Driver(format!("Statement #{stmt_num} failed: {e}")))?;

            let elapsed_ms = stmt_start.elapsed().as_millis() as u64;
            total_rows_affected += res.rows_affected;
            let result_opt = if !res.columns.is_empty() || !res.rows.is_empty() {
                last_result = Some(res.clone());
                Some(res.clone())
            } else {
                None
            };
            outcomes.push(ScriptStatementOutcome {
                index: stmt_num,
                sql_preview: script_sql_preview(clean),
                rows_affected: res.rows_affected,
                execution_time_ms: elapsed_ms,
                result: result_opt,
            });
            executed += 1;
        }

        Ok(ScriptRunResult {
            statements_executed: executed,
            total_rows_affected,
            execution_time_ms: start.elapsed().as_millis() as u64,
            last_result,
            outcomes,
        })
    }

    async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::SeqCst);
        self.client.cancel_all().await;
        drop(self.tunnel.lock().unwrap_or_else(|e| e.into_inner()).take());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use manta_core::MantaError;
    use manta_core::connection::{EngineOptions, EnvTag, HttpAuthMode};
    use manta_core::driver::{
        DataModel, DriverRegistry, ImportBatchMsg, ImportedRow, RowErrorPolicy, SortDirection,
        SortSpec, SqlChunk, Value,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::http::MantaHttpClient;
    use crate::register_builtin_drivers;

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        target: String,
        headers: HashMap<String, String>,
        body: String,
    }

    impl RecordedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .get(&name.to_ascii_lowercase())
                .map(String::as_str)
        }

        fn body_json(&self) -> serde_json::Value {
            serde_json::from_str(&self.body).expect("request body must be valid JSON")
        }
    }

    struct MockHttpReply {
        status: &'static str,
        headers: Vec<(String, String)>,
        body: String,
        delay: Duration,
    }

    impl MockHttpReply {
        fn json(status: &'static str, val: serde_json::Value) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: val.to_string(),
                delay: Duration::ZERO,
            }
        }

        fn raw(status: &'static str, body: impl Into<String>) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: body.into(),
                delay: Duration::ZERO,
            }
        }

        fn empty(status: &'static str) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: String::new(),
                delay: Duration::ZERO,
            }
        }

        fn with_delay(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }
    }

    async fn read_http_request(stream: &mut (impl AsyncReadExt + Unpin)) -> Option<RecordedRequest> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut header_end = None;
        loop {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                break;
            }
        }
        let header_end = header_end?;
        let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let mut lines = head.lines();
        let request_line = lines.next()?;
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?.to_string();
        let target = parts.next()?.to_string();

        let mut headers = HashMap::new();
        let mut content_len = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                if key == "content-length" {
                    content_len = val.parse().unwrap_or(0);
                }
                headers.insert(key, val);
            }
        }

        while buf.len() < header_end + content_len {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let body_end = (header_end + content_len).min(buf.len());
        let body = String::from_utf8_lossy(&buf[header_end..body_end]).into_owned();
        Some(RecordedRequest {
            method,
            target,
            headers,
            body,
        })
    }

    async fn spawn_mock_server<F, Fut>(
        handler: F,
    ) -> (
        u16,
        Arc<Mutex<Vec<RecordedRequest>>>,
        tokio::task::JoinHandle<()>,
    )
    where
        F: Fn(RecordedRequest) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = MockHttpReply> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let rec_srv = recorded.clone();
        let handler = Arc::new(handler);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let rec = rec_srv.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let Some(req) = read_http_request(&mut sock).await else {
                        return;
                    };
                    rec.lock().unwrap().push(req.clone());
                    let reply = handler(req).await;
                    if !reply.delay.is_zero() {
                        tokio::time::sleep(reply.delay).await;
                    }
                    let mut extra_headers = String::new();
                    for (k, v) in reply.headers {
                        extra_headers.push_str(&format!("{k}: {v}\r\n"));
                    }
                    let resp = format!(
                        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n{}",
                        reply.status,
                        reply.body.len(),
                        extra_headers,
                        reply.body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (port, recorded, handle)
    }

    fn test_ssh() -> Arc<SshTunnelManager> {
        Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-druid-test-kh"),
        ))
    }

    fn base_cfg(port: u16) -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("druid-test", EngineKind::Druid, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        cfg.port = Some(port);
        cfg.username = Some("analyst".into());
        cfg.tls.enabled = false;
        cfg.engine_options = Some(EngineOptions::Druid {
            auth_mode: HttpAuthMode::None,
        });
        cfg
    }

    #[tokio::test]
    async fn druid_maps_array_header_and_sql_types_and_cancels_via_delete_sql_query_id() {
        let (slow_started_tx, slow_started_rx) = tokio::sync::oneshot::channel::<String>();
        let slow_started_tx = Arc::new(Mutex::new(Some(slow_started_tx)));
        let (delete_tx, mut delete_rx) = tokio::sync::mpsc::channel::<RecordedRequest>(8);
        let (manual_started_tx, manual_started_rx) = tokio::sync::oneshot::channel::<String>();
        let manual_started_tx = Arc::new(Mutex::new(Some(manual_started_tx)));
        let (stream_started_tx, stream_started_rx) = tokio::sync::oneshot::channel::<String>();
        let stream_started_tx = Arc::new(Mutex::new(Some(stream_started_tx)));
        let (all_started_tx, all_started_rx) = tokio::sync::oneshot::channel::<String>();
        let all_started_tx = Arc::new(Mutex::new(Some(all_started_tx)));

        let (port, recorded, srv) = spawn_mock_server(move |req| {
            let slow_started_tx = slow_started_tx.clone();
            let delete_tx = delete_tx.clone();
            let manual_started_tx = manual_started_tx.clone();
            let stream_started_tx = stream_started_tx.clone();
            let all_started_tx = all_started_tx.clone();
            async move {
                if req.method == "DELETE" {
                    let _ = delete_tx.send(req).await;
                    return MockHttpReply::empty("202 Accepted");
                }
                if req.method != "POST" || req.target != "/druid/v2/sql" {
                    return MockHttpReply::json(
                        "404 Not Found",
                        serde_json::json!({"error": "unexpected path"}),
                    );
                }

                let body = req.body_json();
                assert_eq!(body["resultFormat"], "array");
                assert_eq!(body["header"], true);
                assert_eq!(body["sqlTypesHeader"], true);
                let sql_query_id = body["context"]["sqlQueryId"]
                    .as_str()
                    .expect("context.sqlQueryId must be set")
                    .to_string();
                assert!(
                    uuid::Uuid::parse_str(&sql_query_id).is_ok(),
                    "sqlQueryId must be a valid UUID: {sql_query_id}"
                );

                let sql = body["query"].as_str().unwrap_or("");
                if sql == "SELECT 1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["EXPR$0"], ["BIGINT"], [1]]),
                    );
                }
                if sql == "SELECT * FROM \"typed_ds\"" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([
                            [
                                "id",
                                "cnt",
                                "ratio",
                                "flt",
                                "active",
                                "title",
                                "ts",
                                "amount",
                                "tags",
                                "payload_obj",
                                "payload_str",
                                "empty_col",
                                "weird_int",
                                "weird_float"
                            ],
                            [
                                "BIGINT",
                                "INTEGER",
                                "DOUBLE",
                                "FLOAT",
                                "BOOLEAN",
                                "VARCHAR",
                                "TIMESTAMP",
                                "DECIMAL(10, 2)",
                                "VARCHAR ARRAY",
                                "OTHER",
                                "COMPLEX<json>",
                                "VARCHAR",
                                "BIGINT",
                                "DOUBLE"
                            ],
                            [
                                42,
                                -7,
                                3.25,
                                "NaN",
                                true,
                                "hello",
                                "2026-12-17T09:00:00.000Z",
                                123.45,
                                ["a", "b"],
                                {"k": 1},
                                "{\"nested\":true}",
                                null,
                                "not-an-int",
                                {"unexpected": 1}
                            ],
                            [
                                "9223372036854775807",
                                0,
                                "Infinity",
                                "-Infinity",
                                false,
                                "world",
                                "2026-12-17T10:00:00.000Z",
                                "99.95",
                                [],
                                {"arr": [1, 2]},
                                "plain-text",
                                "present",
                                true,
                                "not-a-float"
                            ]
                        ]),
                    );
                }
                if sql == "SELECT * FROM \"empty_ds\"" {
                    return MockHttpReply::json("200 OK", serde_json::json!([]));
                }
                if sql == "SELECT * FROM \"header_only_ds\"" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["col_a", "col_b"], ["VARCHAR", "BIGINT"]]),
                    );
                }
                if sql == "SELECT * FROM \"bad_sql_err\"" {
                    return MockHttpReply::json(
                        "400 Bad Request",
                        serde_json::json!({
                            "error": "SQL parse failed",
                            "errorMessage": "Object 'bad_sql_err' not found",
                            "errorClass": "org.apache.druid.sql.calcite.planner.CalciteContextException"
                        }),
                    );
                }
                if sql == "SELECT * FROM \"ok_json_err\"" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "error": "Unknown exception",
                            "errorMessage": "Query timed out",
                            "errorClass": "org.apache.druid.query.QueryTimeoutException"
                        }),
                    );
                }
                if sql == "SELECT * FROM \"plain_500_err\"" {
                    return MockHttpReply::raw("500 Internal Server Error", "upstream broker down");
                }
                if sql == "SELECT SCHEMA_NAME FROM INFORMATION_SCHEMA.SCHEMATA ORDER BY SCHEMA_NAME" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([
                            ["SCHEMA_NAME"],
                            ["VARCHAR"],
                            ["INFORMATION_SCHEMA"],
                            ["druid"],
                            ["lookup"],
                            ["sys"]
                        ]),
                    );
                }
                if sql.contains("INFORMATION_SCHEMA.TABLES") {
                    if sql.contains("TABLE_NAME = 'missing'") {
                        return MockHttpReply::json("200 OK", serde_json::json!([]));
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([
                            ["TABLE_NAME", "TABLE_TYPE"],
                            ["VARCHAR", "VARCHAR"],
                            ["wikipedia", "TABLE"],
                            ["wiki_view", "VIEW"]
                        ]),
                    );
                }
                if sql.contains("INFORMATION_SCHEMA.COLUMNS") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([
                            [
                                "TABLE_NAME",
                                "COLUMN_NAME",
                                "DATA_TYPE",
                                "IS_NULLABLE",
                                "COLUMN_DEFAULT"
                            ],
                            ["VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR"],
                            ["wikipedia", "__time", "TIMESTAMP", "NO", null],
                            ["wikipedia", "added", "BIGINT", "YES", "0"],
                            ["wiki_view", "channel", "VARCHAR", "YES", null]
                        ]),
                    );
                }
                if sql == "SELECT * FROM \"slow_drop\"" {
                    if let Some(tx) = slow_started_tx.lock().unwrap().take() {
                        let _ = tx.send(sql_query_id);
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["x"], ["BIGINT"], [1]]),
                    )
                    .with_delay(Duration::from_secs(30));
                }
                if sql == "SELECT * FROM \"slow_manual\"" {
                    if let Some(tx) = manual_started_tx.lock().unwrap().take() {
                        let _ = tx.send(sql_query_id);
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["x"], ["BIGINT"], [2]]),
                    )
                    .with_delay(Duration::from_secs(30));
                }
                if sql == "SELECT * FROM \"slow_stream\"" {
                    if let Some(tx) = stream_started_tx.lock().unwrap().take() {
                        let _ = tx.send(sql_query_id);
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["x"], ["BIGINT"], [3]]),
                    )
                    .with_delay(Duration::from_secs(30));
                }
                if sql == "SELECT * FROM \"slow_cancel_all\"" {
                    if let Some(tx) = all_started_tx.lock().unwrap().take() {
                        let _ = tx.send(sql_query_id);
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["x"], ["BIGINT"], [4]]),
                    )
                    .with_delay(Duration::from_secs(30));
                }
                MockHttpReply::json(
                    "500 Internal Server Error",
                    serde_json::json!({"error": format!("unhandled SQL: {sql}")}),
                )
            }
        })
        .await;

        let mut cfg = base_cfg(port);
        cfg.engine_options = Some(EngineOptions::Druid {
            auth_mode: HttpAuthMode::BearerToken,
        });
        let secrets = ResolvedSecrets {
            access_token: Some("druid-cancel-tok".into()),
            ..Default::default()
        };
        let drv = Arc::new(DruidDriver::connect(&cfg, &secrets, test_ssh()).await.unwrap());

        // Typed array + header + sqlTypesHeader decoding (with trailing semicolon stripped).
        let res = drv
            .execute_read("druid", "SELECT * FROM \"typed_ds\";", None)
            .await
            .unwrap();
        assert_eq!(res.columns.len(), 14);
        assert_eq!(res.columns[0].name, "id");
        assert_eq!(res.columns[0].data_type, "BIGINT");
        assert_eq!(res.columns[7].data_type, "DECIMAL(10, 2)");
        assert_eq!(res.rows.len(), 2);

        assert_eq!(res.rows[0][0], Value::Int(42));
        assert_eq!(res.rows[0][1], Value::Int(-7));
        assert_eq!(res.rows[0][2], Value::Float(3.25));
        match &res.rows[0][3] {
            Value::Float(f) => assert!(f.is_nan(), "expected NaN, got {f}"),
            other => panic!("expected Float(NaN), got {other:?}"),
        }
        assert_eq!(res.rows[0][4], Value::Bool(true));
        assert_eq!(res.rows[0][5], Value::Text("hello".into()));
        assert_eq!(
            res.rows[0][6],
            Value::Text("2026-12-17T09:00:00.000Z".into())
        );
        assert_eq!(res.rows[0][7], Value::Text("123.45".into()));
        assert_eq!(res.rows[0][8], Value::Json(serde_json::json!(["a", "b"])));
        assert_eq!(res.rows[0][9], Value::Json(serde_json::json!({"k": 1})));
        assert_eq!(
            res.rows[0][10],
            Value::Json(serde_json::json!({"nested": true}))
        );
        assert_eq!(res.rows[0][11], Value::Null);
        assert_eq!(res.rows[0][12], Value::Text("not-an-int".into()));
        assert_eq!(res.rows[0][13], Value::Text("{\"unexpected\":1}".into()));

        assert_eq!(res.rows[1][0], Value::Int(i64::MAX));
        assert_eq!(res.rows[1][2], Value::Float(f64::INFINITY));
        assert_eq!(res.rows[1][3], Value::Float(f64::NEG_INFINITY));
        assert_eq!(res.rows[1][7], Value::Text("99.95".into()));
        assert_eq!(res.rows[1][10], Value::Text("plain-text".into()));
        assert_eq!(res.rows[1][12], Value::Text("true".into()));
        assert_eq!(res.rows[1][13], Value::Text("not-a-float".into()));

        // Empty result [] and header-only result.
        let empty = drv
            .execute_read("druid", "SELECT * FROM \"empty_ds\"", None)
            .await
            .unwrap();
        assert!(empty.columns.is_empty());
        assert!(empty.rows.is_empty());

        let header_only = drv
            .execute_read("druid", "SELECT * FROM \"header_only_ds\"", None)
            .await
            .unwrap();
        assert_eq!(header_only.columns.len(), 2);
        assert!(header_only.rows.is_empty());

        // Row limit caps returned rows and marks truncated = true.
        let limited = drv
            .execute_read("druid", "SELECT * FROM \"typed_ds\"", Some(1))
            .await
            .unwrap();
        assert_eq!(limited.rows.len(), 1);
        assert!(limited.truncated);

        // Druid JSON error mapping (both 4xx and 200 JSON error) + plain 500 fallback.
        let err = drv
            .execute_read("druid", "SELECT * FROM \"bad_sql_err\"", None)
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Driver(_)), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains("SQL parse failed"), "{msg}");
        assert!(msg.contains("CalciteContextException"), "{msg}");
        assert!(msg.contains("Object 'bad_sql_err' not found"), "{msg}");

        let ok_err = drv
            .execute_read("druid", "SELECT * FROM \"ok_json_err\"", None)
            .await
            .unwrap_err();
        assert!(matches!(ok_err, MantaError::Driver(_)), "{ok_err:?}");
        assert!(ok_err.to_string().contains("Query timed out"), "{ok_err}");

        let plain_err = drv
            .execute_read("druid", "SELECT * FROM \"plain_500_err\"", None)
            .await
            .unwrap_err();
        assert!(matches!(plain_err, MantaError::Driver(_)), "{plain_err:?}");
        assert!(
            plain_err.to_string().contains("upstream broker down"),
            "{plain_err}"
        );

        // Schema introspection: list_databases + get_schema (including escaping and default db).
        assert_eq!(drv.list_databases().await.unwrap(), vec!["druid"]);

        let schema = drv.get_schema("", None).await.unwrap();
        assert_eq!(schema.database, "druid");
        assert_eq!(schema.objects.len(), 2);
        assert_eq!(schema.objects[0].name, "wikipedia");
        assert_eq!(schema.objects[0].schema, None);
        assert_eq!(schema.objects[0].kind, "table");
        assert!(!schema.objects[0].columns[0].nullable);
        assert_eq!(
            schema.objects[0].columns[1].default_value.as_deref(),
            Some("0")
        );
        assert_eq!(schema.objects[1].name, "wiki_view");
        assert_eq!(schema.objects[1].kind, "view");

        // Escapes single quotes and rejects NUL bytes.
        let _ = drv.get_schema("o'malley", None).await.unwrap();
        assert!(
            recorded
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.body.contains("TABLE_SCHEMA = 'o''malley'"))
        );
        assert!(matches!(
            drv.get_schema("bad\0db", None).await,
            Err(MantaError::QueryRejected(_))
        ));
        assert!(matches!(
            drv.get_schema("druid", Some("missing")).await,
            Err(MantaError::Driver(m)) if m.contains("object not found")
        ));

        // 1. Drop-on-abort of in-flight execute_read sends DELETE /druid/v2/sql/<sqlQueryId> with auth.
        let drv_drop = drv.clone();
        let drop_handle = tokio::spawn(async move {
            drv_drop
                .execute_read("druid", "SELECT * FROM \"slow_drop\"", None)
                .await
        });
        let drop_qid = tokio::time::timeout(Duration::from_secs(2), slow_started_rx)
            .await
            .expect("slow_drop POST must start")
            .unwrap();
        drop_handle.abort();
        let _ = drop_handle.await;

        let del1 = tokio::time::timeout(Duration::from_secs(2), delete_rx.recv())
            .await
            .expect("dropping execute_read must DELETE /druid/v2/sql/<sqlQueryId>")
            .unwrap();
        assert_eq!(del1.target, format!("/druid/v2/sql/{drop_qid}"));
        assert_eq!(del1.header("authorization"), Some("Bearer druid-cancel-tok"));

        // 2. Drop-on-abort of in-flight stream_read while POST is pending sends DELETE /druid/v2/sql/<sqlQueryId>.
        let drv_stream = drv.clone();
        let (stx, _srx) = tokio::sync::mpsc::channel(4);
        let stream_handle = tokio::spawn(async move {
            drv_stream
                .stream_read(
                    "druid",
                    ReadSource::Query("SELECT * FROM \"slow_stream\"".into()),
                    10,
                    stx,
                )
                .await
        });
        let stream_qid = tokio::time::timeout(Duration::from_secs(2), stream_started_rx)
            .await
            .expect("slow_stream POST must start")
            .unwrap();
        stream_handle.abort();
        let _ = stream_handle.await;

        let del2 = tokio::time::timeout(Duration::from_secs(2), delete_rx.recv())
            .await
            .expect("dropping stream_read during POST must DELETE /druid/v2/sql/<sqlQueryId>")
            .unwrap();
        assert_eq!(del2.target, format!("/druid/v2/sql/{stream_qid}"));

        // 3. Explicit cancel_query sends DELETE once (not duplicated when aborted future drops).
        let drv_man = drv.clone();
        let man_handle = tokio::spawn(async move {
            drv_man
                .execute_read("druid", "SELECT * FROM \"slow_manual\"", None)
                .await
        });
        let manual_qid = tokio::time::timeout(Duration::from_secs(2), manual_started_rx)
            .await
            .expect("slow_manual POST must start")
            .unwrap();
        drv.cancel_query(&manual_qid).await.unwrap();
        let del3 = tokio::time::timeout(Duration::from_secs(2), delete_rx.recv())
            .await
            .expect("cancel_query must send DELETE")
            .unwrap();
        assert_eq!(del3.target, format!("/druid/v2/sql/{manual_qid}"));
        man_handle.abort();
        let _ = man_handle.await;
        tokio::task::yield_now().await;
        assert_eq!(drv.cancels_fired(), 3);

        // 4. cancel() cancels all currently active queries without holding mutex across await.
        let drv_all = drv.clone();
        let all_handle = tokio::spawn(async move {
            drv_all
                .execute_read("druid", "SELECT * FROM \"slow_cancel_all\"", None)
                .await
        });
        let all_qid = tokio::time::timeout(Duration::from_secs(2), all_started_rx)
            .await
            .expect("slow_cancel_all POST must start")
            .unwrap();
        drv.cancel().await.unwrap();
        let del4 = tokio::time::timeout(Duration::from_secs(2), delete_rx.recv())
            .await
            .expect("cancel() must send DELETE for active queries")
            .unwrap();
        assert_eq!(del4.target, format!("/druid/v2/sql/{all_qid}"));
        all_handle.abort();
        let _ = all_handle.await;
        tokio::task::yield_now().await;
        assert_eq!(drv.cancels_fired(), 4);

        srv.abort();
    }

    #[tokio::test]
    async fn druid_list_databases_falls_back_to_druid_when_filtered_empty() {
        let (port, _recorded, srv) = spawn_mock_server(|req| async move {
            let body = req.body_json();
            let sql = body["query"].as_str().unwrap_or("");
            if sql == "SELECT 1" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!([["EXPR$0"], ["BIGINT"], [1]]),
                );
            }
            MockHttpReply::json(
                "200 OK",
                serde_json::json!([
                    ["SCHEMA_NAME"],
                    ["VARCHAR"],
                    ["INFORMATION_SCHEMA"],
                    ["sys"],
                    ["lookup"]
                ]),
            )
        })
        .await;

        let drv = DruidDriver::connect(&base_cfg(port), &ResolvedSecrets::default(), test_ssh())
            .await
            .unwrap();
        assert_eq!(drv.list_databases().await.unwrap(), vec!["druid"]);
        srv.abort();
    }

    #[tokio::test]
    async fn druid_layer2_classifier_rejects_writes_extern_and_multi_statement_before_http() {
        let post_hits = Arc::new(AtomicUsize::new(0));
        let post_hits_srv = post_hits.clone();
        let (port, _recorded, srv) = spawn_mock_server(move |req| {
            let post_hits_srv = post_hits_srv.clone();
            async move {
                post_hits_srv.fetch_add(1, Ordering::SeqCst);
                let body = req.body_json();
                let sql = body["query"].as_str().unwrap_or("");
                if sql.starts_with("EXPLAIN PLAN FOR") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["PLAN"], ["VARCHAR"], ["DruidQueryRel"]]),
                    );
                }
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!([["EXPR$0"], ["BIGINT"], [1]]),
                )
            }
        })
        .await;

        let drv = DruidDriver::connect(&base_cfg(port), &ResolvedSecrets::default(), test_ssh())
            .await
            .unwrap();
        let hits_after_connect = post_hits.load(Ordering::SeqCst);

        for bad_sql in [
            "DROP TABLE \"wikipedia\"",
            "INSERT INTO \"wikipedia\" SELECT * FROM \"src\"",
            "REPLACE INTO \"wikipedia\" OVERWRITE ALL SELECT * FROM \"src\"",
            "SELECT * FROM TABLE(EXTERN('{\"type\":\"local\"}'))",
            "EXPLAIN PLAN FOR SELECT * FROM TABLE(EXTERN('{\"type\":\"local\"}'))",
            "SELECT 1; DROP TABLE \"wikipedia\"",
            "SELECT 1; SELECT 2",
        ] {
            let err = drv.execute_read("druid", bad_sql, None).await.unwrap_err();
            assert!(
                matches!(err, MantaError::QueryRejected(_)),
                "expected QueryRejected for `{bad_sql}`, got {err:?}"
            );
        }

        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        assert!(matches!(
            drv.stream_read(
                "druid",
                ReadSource::Query("SELECT * FROM TABLE(EXTERN('{\"type\":\"local\"}'))".into()),
                10,
                tx.clone(),
            )
            .await,
            Err(MantaError::QueryRejected(_))
        ));
        assert!(matches!(
            drv.stream_read(
                "druid",
                ReadSource::Object {
                    object: "wikipedia".into(),
                    filter: Some("1=1) UNION ALL SELECT EXTERN('x'".into()),
                    sort: vec![],
                },
                10,
                tx,
            )
            .await,
            Err(MantaError::QueryRejected(_))
        ));
        assert!(matches!(
            drv.fetch_page(
                "druid",
                PageRequest {
                    object: "wikipedia".into(),
                    limit: 10,
                    offset: 0,
                    sort: vec![],
                    filter: Some("1=1; DROP TABLE \"wikipedia\"".into()),
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await,
            Err(MantaError::QueryRejected(_))
        ));

        assert_eq!(
            post_hits.load(Ordering::SeqCst),
            hits_after_connect,
            "Layer 2 rejections must not send any HTTP POST"
        );

        // EXPLAIN PLAN FOR SELECT is read-only and allowed.
        let plan = drv
            .execute_read(
                "druid",
                "EXPLAIN PLAN FOR SELECT * FROM \"wikipedia\" LIMIT 10",
                None,
            )
            .await
            .unwrap();
        assert_eq!(plan.rows, vec![vec![Value::Text("DruidQueryRel".into())]]);

        srv.abort();
    }

    #[tokio::test]
    async fn druid_auth_modes_fallback_errors_and_secret_redaction() {
        let mode_cell = Arc::new(Mutex::new("ok"));
        let mode_srv = mode_cell.clone();

        let (port, recorded, srv) = spawn_mock_server(move |_req| {
            let mode = *mode_srv.lock().unwrap();
            async move {
                match mode {
                    "401" => MockHttpReply::raw("401 Unauthorized", "Invalid token"),
                    "403" => MockHttpReply::json(
                        "403 Forbidden",
                        serde_json::json!({"error": "AccessDenied", "errorMessage": "Forbidden"}),
                    ),
                    _ => MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["EXPR$0"], ["BIGINT"], [1]]),
                    ),
                }
            }
        })
        .await;

        // 1. BearerToken
        let mut bearer_cfg = base_cfg(port);
        bearer_cfg.engine_options = Some(EngineOptions::Druid {
            auth_mode: HttpAuthMode::BearerToken,
        });
        let bearer_secrets = ResolvedSecrets {
            access_token: Some("druid-jwt-secret-999".into()),
            ..Default::default()
        };
        let bearer_drv = DruidDriver::connect(&bearer_cfg, &bearer_secrets, test_ssh())
            .await
            .unwrap();
        let dbg_bearer = format!("{bearer_drv:?}");
        assert!(!dbg_bearer.contains("druid-jwt-secret-999"), "{dbg_bearer}");
        assert_eq!(
            recorded.lock().unwrap().last().unwrap().header("authorization"),
            Some("Bearer druid-jwt-secret-999")
        );

        // 2. Basic ("analyst:pw-secret-123" -> base64 "YW5hbHlzdDpwdy1zZWNyZXQtMTIz")
        let mut basic_cfg = base_cfg(port);
        basic_cfg.engine_options = Some(EngineOptions::Druid {
            auth_mode: HttpAuthMode::Basic,
        });
        let basic_secrets = ResolvedSecrets {
            password: Some("pw-secret-123".into()),
            ..Default::default()
        };
        let basic_drv = DruidDriver::connect(&basic_cfg, &basic_secrets, test_ssh())
            .await
            .unwrap();
        let dbg_basic = format!("{basic_drv:?}");
        assert!(!dbg_basic.contains("pw-secret-123"), "{dbg_basic}");
        assert_eq!(
            recorded.lock().unwrap().last().unwrap().header("authorization"),
            Some("Basic YW5hbHlzdDpwdy1zZWNyZXQtMTIz")
        );

        // 3. HttpAuthMode::None falls back to dynamically resolved secrets (e.g. credential_profile_id).
        let none_cfg = base_cfg(port);
        DruidDriver::connect(
            &none_cfg,
            &ResolvedSecrets {
                access_token: Some("dyn-bearer-xyz".into()),
                ..Default::default()
            },
            test_ssh(),
        )
        .await
        .unwrap();
        assert_eq!(
            recorded.lock().unwrap().last().unwrap().header("authorization"),
            Some("Bearer dyn-bearer-xyz")
        );

        DruidDriver::connect(
            &none_cfg,
            &ResolvedSecrets {
                password: Some("pw-secret-123".into()),
                ..Default::default()
            },
            test_ssh(),
        )
        .await
        .unwrap();
        assert_eq!(
            recorded.lock().unwrap().last().unwrap().header("authorization"),
            Some("Basic YW5hbHlzdDpwdy1zZWNyZXQtMTIz")
        );

        DruidDriver::connect(&none_cfg, &ResolvedSecrets::default(), test_ssh())
            .await
            .unwrap();
        assert_eq!(
            recorded.lock().unwrap().last().unwrap().header("authorization"),
            None
        );

        // Missing or invalid credentials -> Auth error.
        assert!(matches!(
            DruidDriver::connect(&bearer_cfg, &ResolvedSecrets::default(), test_ssh()).await,
            Err(MantaError::Auth(_))
        ));
        assert!(matches!(
            DruidDriver::connect(&basic_cfg, &ResolvedSecrets::default(), test_ssh()).await,
            Err(MantaError::Auth(_))
        ));
        let mut bad_user_cfg = basic_cfg.clone();
        bad_user_cfg.username = Some("bad:user".into());
        assert!(matches!(
            DruidDriver::connect(&bad_user_cfg, &basic_secrets, test_ssh()).await,
            Err(MantaError::Auth(_))
        ));

        // 401 and 403 map to Auth without leaking secrets.
        *mode_cell.lock().unwrap() = "401";
        let err_401 = DruidDriver::connect(&bearer_cfg, &bearer_secrets, test_ssh())
            .await
            .unwrap_err();
        assert!(matches!(err_401, MantaError::Auth(_)), "{err_401:?}");
        assert!(!format!("{err_401:?} {err_401}").contains("druid-jwt-secret-999"));

        *mode_cell.lock().unwrap() = "403";
        let err_403 = bearer_drv.ping().await.unwrap_err();
        assert!(matches!(err_403, MantaError::Auth(_)), "{err_403:?}");

        srv.abort();
    }

    #[tokio::test]
    async fn druid_capabilities_pagination_stream_writes_close_and_registry() {
        let (close_started_tx, close_started_rx) = tokio::sync::oneshot::channel::<String>();
        let close_started_tx = Arc::new(Mutex::new(Some(close_started_tx)));
        let (delete_tx, delete_rx) = tokio::sync::oneshot::channel::<RecordedRequest>();
        let delete_tx = Arc::new(Mutex::new(Some(delete_tx)));

        let (port, recorded, srv) = spawn_mock_server(move |req| {
            let close_started_tx = close_started_tx.clone();
            let delete_tx = delete_tx.clone();
            async move {
                if req.method == "DELETE" {
                    if let Some(tx) = delete_tx.lock().unwrap().take() {
                        let _ = tx.send(req);
                    }
                    return MockHttpReply::empty("202 Accepted");
                }
                let body = req.body_json();
                let sql = body["query"].as_str().unwrap_or("");
                let qid = body["context"]["sqlQueryId"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();

                if sql == "SELECT 1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["EXPR$0"], ["BIGINT"], [1]]),
                    );
                }
                if sql.starts_with("SELECT COUNT(*)") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["EXPR$0"], ["BIGINT"], [42]]),
                    );
                }
                if sql.starts_with("SELECT * FROM \"wikipedia\"") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["id"], ["BIGINT"], [101], [102], [103]]),
                    );
                }
                if sql == "SELECT * FROM \"zero_rows\"" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["id"], ["BIGINT"]]),
                    );
                }
                if sql.starts_with("INSERT INTO") || sql.starts_with("REPLACE INTO") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["numRowsModified"], ["BIGINT"], [5]]),
                    );
                }
                if sql == "SELECT * FROM \"close_slow\"" {
                    if let Some(tx) = close_started_tx.lock().unwrap().take() {
                        let _ = tx.send(qid);
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!([["x"], ["BIGINT"], [1]]),
                    )
                    .with_delay(Duration::from_secs(30));
                }
                MockHttpReply::json(
                    "400 Bad Request",
                    serde_json::json!({"error": format!("unhandled: {sql}")}),
                )
            }
        })
        .await;

        let mut reg = DriverRegistry::new();
        register_builtin_drivers(&mut reg, test_ssh());
        assert!(reg.supports(EngineKind::Druid));

        let drv_dyn = reg
            .connect(base_cfg(port), ResolvedSecrets::default())
            .await
            .unwrap();
        assert_eq!(drv_dyn.engine(), EngineKind::Druid);

        let caps = drv_dyn.capabilities();
        assert_eq!(caps.data_model, DataModel::Tabular);
        assert!(!caps.supports_schemas);
        assert!(!caps.supports_transactions);
        assert!(caps.supports_explain);
        assert!(caps.supports_cancel);
        assert!(!caps.supports_inline_edit);
        assert!(caps.supports_pagination);

        // fetch_page offset == 0 emits LIMIT without OFFSET; offset > 0 emits LIMIT ... OFFSET ...
        let page0 = drv_dyn
            .fetch_page(
                "druid",
                PageRequest {
                    object: "wikipedia".into(),
                    limit: 10,
                    offset: 0,
                    sort: vec![],
                    filter: None,
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page0.total_count, Some(42));
        assert!(recorded.lock().unwrap().iter().any(|r| {
            r.method == "POST"
                && r.body_json()["query"].as_str() == Some("SELECT * FROM \"wikipedia\" LIMIT 10")
        }));

        let page1 = drv_dyn
            .fetch_page(
                "druid",
                PageRequest {
                    object: "wikipedia".into(),
                    limit: 25,
                    offset: 50,
                    sort: vec![SortSpec {
                        column: "id".into(),
                        direction: SortDirection::Desc,
                    }],
                    filter: Some("id > 0".into()),
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page1.total_count, Some(42));
        assert!(recorded.lock().unwrap().iter().any(|r| {
            r.method == "POST"
                && r.body_json()["query"].as_str()
                    == Some(
                        "SELECT * FROM \"wikipedia\" WHERE (id > 0) ORDER BY \"id\" DESC LIMIT 25 OFFSET 50",
                    )
        }));

        // stream_read sends Columns once (including 0 rows) and chunks Rows by batch.
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let n = drv_dyn
            .stream_read(
                "druid",
                ReadSource::Object {
                    object: "wikipedia".into(),
                    filter: None,
                    sort: vec![],
                },
                2,
                tx,
            )
            .await
            .unwrap();
        assert_eq!(n, 3);
        let mut batches = Vec::new();
        while let Some(b) = rx.recv().await {
            batches.push(b);
        }
        assert!(matches!(batches[0], ReadBatch::Columns(_)));
        assert_eq!(
            batches[1],
            ReadBatch::Rows(vec![vec![Value::Int(101)], vec![Value::Int(102)]])
        );
        assert_eq!(batches[2], ReadBatch::Rows(vec![vec![Value::Int(103)]]));

        let (tx0, mut rx0) = tokio::sync::mpsc::channel(4);
        let n0 = drv_dyn
            .stream_read(
                "druid",
                ReadSource::Query("SELECT * FROM \"zero_rows\"".into()),
                5,
                tx0,
            )
            .await
            .unwrap();
        assert_eq!(n0, 0);
        assert!(matches!(rx0.recv().await, Some(ReadBatch::Columns(_))));
        assert!(rx0.recv().await.is_none());

        // Unsupported mutations/edits/import_rows
        assert!(matches!(
            drv_dyn.apply_edits("druid", "wikipedia", &[]).await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            drv_dyn.apply_mutations("druid", "wikipedia", &[]).await,
            Err(MantaError::Unsupported(_))
        ));
        let (btx, brx) = tokio::sync::mpsc::channel(2);
        let (ptx, _prx) = tokio::sync::mpsc::channel(2);
        btx.send(ImportBatchMsg::Batch(vec![ImportedRow {
            row_number: 1,
            values: vec![Value::Int(1)],
        }]))
        .await
        .unwrap();
        drop(btx);
        assert!(matches!(
            drv_dyn
                .import_rows(
                    "druid",
                    RowImportPlan {
                        create_table_sql: None,
                        target_table: "wikipedia".into(),
                        columns: vec!["id".into()],
                        single_transaction: false,
                        on_error: RowErrorPolicy::StopKeep,
                    },
                    brx,
                    ptx,
                )
                .await,
            Err(MantaError::Unsupported(_))
        ));

        // execute_write / execute_script / import_sql
        let wr = drv_dyn
            .execute_write(
                "druid",
                "INSERT INTO \"wikipedia\" SELECT * FROM \"src\";",
            )
            .await
            .unwrap();
        assert_eq!(wr.rows[0][0], Value::Int(5));

        assert!(matches!(
            drv_dyn
                .execute_script("druid", &["SELECT 1".into()], true, None)
                .await,
            Err(MantaError::Unsupported(_))
        ));
        let scr = drv_dyn
            .execute_script(
                "druid",
                &["REPLACE INTO \"wikipedia\" OVERWRITE ALL SELECT * FROM \"src\";".into()],
                false,
                None,
            )
            .await
            .unwrap();
        assert_eq!(scr.statements_executed, 1);

        let (_stx, srx) = tokio::sync::mpsc::channel(2);
        let (ptx, _prx) = tokio::sync::mpsc::channel(2);
        assert!(matches!(
            drv_dyn.import_sql("druid", true, false, srx, ptx).await,
            Err(MantaError::Unsupported(_))
        ));

        let (stx, srx) = tokio::sync::mpsc::channel(4);
        let (ptx, _prx) = tokio::sync::mpsc::channel(4);
        stx.send(SqlStreamMsg::Statement(SqlChunk {
            index: 1,
            line: 1,
            sql: "INSERT INTO \"wikipedia\" SELECT * FROM \"src\";".into(),
        }))
        .await
        .unwrap();
        stx.send(SqlStreamMsg::Finish).await.unwrap();
        let imp = drv_dyn
            .import_sql("druid", false, false, srx, ptx)
            .await
            .unwrap();
        assert_eq!(imp.executed, 1);
        assert_eq!(imp.failed_count, 0);

        // close() cancels active queries and prevents subsequent calls.
        let drv_c = drv_dyn.clone();
        let h = tokio::spawn(async move {
            drv_c
                .execute_read("druid", "SELECT * FROM \"close_slow\"", None)
                .await
        });
        let close_qid = tokio::time::timeout(Duration::from_secs(2), close_started_rx)
            .await
            .unwrap()
            .unwrap();
        drv_dyn.close().await.unwrap();
        let del_close = tokio::time::timeout(Duration::from_secs(2), delete_rx)
            .await
            .expect("close() must DELETE active query")
            .unwrap();
        assert_eq!(del_close.target, format!("/druid/v2/sql/{close_qid}"));
        h.abort();
        let _ = h.await;

        assert!(matches!(
            drv_dyn.execute_read("druid", "SELECT 1", None).await,
            Err(MantaError::Connection(_))
        ));

        srv.abort();
    }

    #[tokio::test]
    async fn druid_tunneled_https_preserves_sni_and_host_header() {
        let dir = tempfile::tempdir().unwrap();
        let cert =
            rcgen::generate_simple_self_signed(vec!["druid.example.test".to_string()]).unwrap();
        let ca_pem_path = dir.path().join("ca.pem");
        std::fs::write(&ca_pem_path, cert.cert.pem()).unwrap();

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert_der = rustls::pki_types::CertificateDer::from(cert.cert.der().to_vec());
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()),
        );
        let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_port = listener.local_addr().unwrap().port();
        let observed_sni = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let observed_host = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let sni_srv = observed_sni.clone();
        let host_srv = observed_host.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let sni_srv = sni_srv.clone();
                let host_srv = host_srv.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls_stream) = acceptor.accept(tcp).await {
                        sni_srv
                            .lock()
                            .unwrap()
                            .push(tls_stream.get_ref().1.server_name().map(str::to_string));
                        let Some(req) = read_http_request(&mut tls_stream).await else {
                            return;
                        };
                        host_srv
                            .lock()
                            .unwrap()
                            .push(req.header("host").map(str::to_string));
                        let body =
                            serde_json::json!([["ok"], ["VARCHAR"], ["via-tunnel"]]).to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = tls_stream.write_all(resp.as_bytes()).await;
                        let _ = tls_stream.shutdown().await;
                    }
                });
            }
        });

        let mut cfg = ConnectionConfig::new("druid-tls", EngineKind::Druid, EnvTag::Prod);
        cfg.host = Some("druid.example.test".into());
        cfg.port = Some(8888);
        cfg.tls.enabled = true;
        cfg.tls.ca_cert_path = Some(ca_pem_path);
        cfg.engine_options = Some(EngineOptions::Druid {
            auth_mode: HttpAuthMode::BearerToken,
        });
        let secrets = ResolvedSecrets {
            access_token: Some("tls-secret".into()),
            ..Default::default()
        };

        let http = Arc::new(
            MantaHttpClient::from_config_with_tunnel_port(
                &cfg,
                &secrets,
                "druid.example.test",
                8888,
                Some(tls_port),
            )
            .unwrap(),
        );
        let drv = DruidDriver::from_http_client_for_test(&cfg, &secrets, http).unwrap();
        let res = drv
            .execute_read("druid", "SELECT 'via-tunnel' AS ok", None)
            .await
            .unwrap();
        assert_eq!(res.rows, vec![vec![Value::Text("via-tunnel".into())]]);
        assert_eq!(
            observed_sni.lock().unwrap().first().and_then(|s| s.as_deref()),
            Some("druid.example.test")
        );
        assert_eq!(
            observed_host.lock().unwrap().first().and_then(|s| s.as_deref()),
            Some("druid.example.test")
        );

        srv.abort();
    }
}
