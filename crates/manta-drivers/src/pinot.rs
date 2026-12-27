//! Apache Pinot broker/controller HTTP SQL driver (`POST /query/sql` + optional controller
//! `GET /tables` and `GET /tables/{name}/schema` with broker `SHOW TABLES` fallback),
//! with optional SSH/SOCKS5/command tunnel and rustls TLS (`ring`).

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{
    ConnectionConfig, EngineKind, EngineOptions, HttpAuthMode, ResolvedSecrets,
};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, ImportBatchMsg,
    ObjectSchema, PageRequest, QueryResult, ReadBatch, ReadSource, ReferencingKey,
    RoutineDefinition, RoutineInfo, RowImportOutcome, RowImportPlan, RowImportProgress,
    RowMutation, SchemaSummary, ScriptRunResult, SqlImportOutcome, SqlImportProgress, SqlStreamMsg,
    Value,
};
use manta_core::{MantaError, Result};
use reqwest::header::{ACCEPT, HeaderValue};
use reqwest::{RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};

use crate::http::{HttpResponse, MantaHttpClient};
use crate::sql_util::{build_select_sql_in, quote_ident};
use crate::ssh::{ActiveTunnel, SshTunnelManager};

const DEFAULT_PINOT_PORT: u16 = 8099;
const DEFAULT_PINOT_DATABASE: &str = "default";
const MAX_ERROR_SNIPPET_CHARS: usize = 400;

#[derive(Clone)]
enum PinotAuth {
    None,
    Basic { username: String, password: String },
    Bearer { token: String },
}

impl fmt::Debug for PinotAuth {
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

impl PinotAuth {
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
                            "Pinot BearerToken authentication requires an access token".into(),
                        )
                    })?;
                validate_bearer_token(raw)?;
                Ok(Self::Bearer {
                    token: raw.to_string(),
                })
            }
            HttpAuthMode::Basic => {
                let pw = password.ok_or_else(|| {
                    MantaError::Auth("Pinot Basic authentication requires a password".into())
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
            "Pinot bearer token contains invalid control characters".into(),
        ));
    }
    HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
        MantaError::Auth("Pinot bearer token cannot be encoded in Authorization header".into())
    })?;
    Ok(())
}

fn validate_basic_credentials(username: &str, password: &str) -> Result<()> {
    if username.contains(':') || username.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MantaError::Auth(
            "Pinot username contains invalid characters for Basic authentication".into(),
        ));
    }
    if password.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(MantaError::Auth(
            "Pinot password contains invalid control characters".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ValidatedControllerUrl {
    scheme: &'static str,
    host: String,
    port: u16,
    base_path: String,
}

fn validate_controller_url(raw: &str) -> Result<ValidatedControllerUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MantaError::Connection(
            "Pinot controller_url cannot be empty".into(),
        ));
    }
    if trimmed
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return Err(MantaError::Connection(
            "Pinot controller_url contains invalid control or whitespace characters".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| MantaError::Connection(format!("invalid Pinot controller_url: {e}")))?;

    let scheme = match parsed.scheme() {
        "http" => "http",
        "https" => "https",
        other => {
            return Err(MantaError::Connection(format!(
                "unsupported Pinot controller_url scheme '{other}'; only http and https are allowed"
            )));
        }
    };

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(MantaError::Connection(
            "Pinot controller_url must not contain embedded credentials".into(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(MantaError::Connection(
            "Pinot controller_url must not contain query parameters or fragments".into(),
        ));
    }

    let host = parsed
        .host_str()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            MantaError::Connection("Pinot controller_url must include a non-empty host".into())
        })?
        .to_string();
    let port = parsed.port_or_known_default().ok_or_else(|| {
        MantaError::Connection("Pinot controller_url is missing a valid port".into())
    })?;
    let base_path = parsed.path().trim_end_matches('/').to_string();

    Ok(ValidatedControllerUrl {
        scheme,
        host,
        port,
        base_path,
    })
}

fn extract_pinot_options(cfg: &ConnectionConfig) -> (Option<&str>, HttpAuthMode) {
    match cfg.engine_options.as_ref() {
        Some(EngineOptions::Pinot {
            controller_url,
            auth_mode,
        }) => (
            controller_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            *auth_mode,
        ),
        Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::Redshift { .. }
            | EngineOptions::TrinoPresto { .. }
            | EngineOptions::Druid { .. }
            | EngineOptions::Snowflake { .. }
            | EngineOptions::BigQuery { .. }
            | EngineOptions::Databricks { .. }
            | EngineOptions::Athena { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        )
        | None => (None, HttpAuthMode::None),
    }
}

struct PinotControllerClient {
    http: Arc<MantaHttpClient>,
    base_path: String,
}

impl fmt::Debug for PinotControllerClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinotControllerClient")
            .field("base_url", &self.http.base_url())
            .field("base_path", &self.base_path)
            .finish()
    }
}

impl PinotControllerClient {
    fn build(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        validated: &ValidatedControllerUrl,
    ) -> Result<Self> {
        // Controller connects directly via HTTP/HTTPS (the connection's SSH tunnel targets the
        // broker host:port) while reusing the connection's TLS/mTLS trust configuration.
        let mut controller_cfg = cfg.clone();
        controller_cfg.tls.enabled = validated.scheme == "https";
        let http = Arc::new(MantaHttpClient::from_config_with_tunnel_port(
            &controller_cfg,
            secrets,
            &validated.host,
            validated.port,
            None,
        )?);
        Ok(Self {
            http,
            base_path: validated.base_path.clone(),
        })
    }

    fn endpoint(&self, path: &str) -> String {
        let rel = path.trim_start_matches('/');
        if self.base_path.is_empty() {
            self.http.url(rel)
        } else {
            self.http
                .url(&format!("{}/{}", self.base_path.trim_start_matches('/'), rel))
        }
    }
}

#[derive(Serialize)]
struct PinotSqlRequest<'a> {
    sql: &'a str,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

fn default_true() -> bool {
    true
}

fn deserialize_null_default_true<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<bool>::deserialize(deserializer).map(|opt| opt.unwrap_or(true))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinotSqlResponse {
    #[serde(default)]
    result_table: Option<PinotResultTable>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    exceptions: Vec<PinotException>,
    #[serde(default)]
    #[allow(dead_code)]
    num_rows_result_set: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinotResultTable {
    data_schema: PinotDataSchema,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    rows: Vec<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinotDataSchema {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    column_names: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    column_data_types: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinotException {
    #[serde(default)]
    error_code: Option<i64>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PinotHttpErrorBody {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PinotTablesResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    tables: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinotTableSchema {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    dimension_field_specs: Vec<PinotFieldSpec>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    metric_field_specs: Vec<PinotFieldSpec>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    date_time_field_specs: Vec<PinotFieldSpec>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    primary_key_columns: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PinotFieldSpec {
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    data_type: String,
    #[serde(
        default = "default_true",
        deserialize_with = "deserialize_null_default_true"
    )]
    single_value_field: bool,
    #[serde(default)]
    default_null_value: Option<serde_json::Value>,
    #[serde(default)]
    not_null: Option<bool>,
}

fn decode_pinot_response(
    resp: HttpResponse,
    limit: Option<usize>,
    elapsed_ms: u64,
) -> Result<QueryResult> {
    if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(format_auth_error("Pinot", &resp));
    }

    if !resp.is_success() {
        if let Ok(parsed) = resp.json::<PinotSqlResponse>()
            && !parsed.exceptions.is_empty()
        {
            return Err(format_pinot_exceptions(&parsed.exceptions));
        }
        let detail = extract_http_error_detail(&resp);
        return Err(MantaError::Driver(format!(
            "Pinot HTTP {}: {}",
            resp.status.as_u16(),
            if detail.is_empty() {
                "empty error response".to_string()
            } else {
                detail
            }
        )));
    }

    if resp.body.trim_ascii().is_empty() {
        return Ok(QueryResult {
            execution_time_ms: elapsed_ms,
            ..Default::default()
        });
    }

    let parsed: PinotSqlResponse = resp.json()?;
    if !parsed.exceptions.is_empty() {
        return Err(format_pinot_exceptions(&parsed.exceptions));
    }

    let Some(result_table) = parsed.result_table else {
        return Ok(QueryResult {
            execution_time_ms: elapsed_ms,
            ..Default::default()
        });
    };

    let columns: Vec<ColumnInfo> = result_table
        .data_schema
        .column_names
        .into_iter()
        .enumerate()
        .map(|(i, name)| ColumnInfo {
            name,
            data_type: result_table
                .data_schema
                .column_data_types
                .get(i)
                .cloned()
                .unwrap_or_default(),
            nullable: true,
            ..Default::default()
        })
        .collect();

    let total_rows = result_table.rows.len();
    let cap = limit.map_or(total_rows, |l| l.min(total_rows));
    let mut rows = Vec::with_capacity(cap);
    let mut truncated = false;

    for raw_row in result_table.rows {
        if limit.is_some_and(|l| rows.len() >= l) {
            truncated = true;
            break;
        }
        rows.push(decode_pinot_row(&columns, raw_row));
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

fn format_pinot_exceptions(exceptions: &[PinotException]) -> MantaError {
    let parts: Vec<String> = exceptions
        .iter()
        .map(|ex| {
            let msg = ex
                .message
                .as_deref()
                .map(sanitize_snippet)
                .filter(|s| !s.is_empty());
            match (ex.error_code, msg) {
                (Some(code), Some(m)) => format!("[code {code}] {m}"),
                (Some(code), None) => format!("[code {code}] query execution failed"),
                (None, Some(m)) => m,
                (None, None) => "unknown Pinot exception".to_string(),
            }
        })
        .collect();
    MantaError::Driver(format!("Pinot query error: {}", parts.join("; ")))
}

fn format_auth_error(label: &str, resp: &HttpResponse) -> MantaError {
    let detail = extract_http_error_detail(resp);
    let msg = if detail.is_empty() {
        format!(
            "{label} authentication failed (HTTP {})",
            resp.status.as_u16()
        )
    } else {
        format!(
            "{label} authentication failed (HTTP {}: {detail})",
            resp.status.as_u16()
        )
    };
    MantaError::Auth(msg)
}

fn extract_http_error_detail(resp: &HttpResponse) -> String {
    if let Ok(parsed) = resp.json::<PinotSqlResponse>()
        && !parsed.exceptions.is_empty()
    {
        return parsed
            .exceptions
            .iter()
            .filter_map(|ex| ex.message.as_deref().map(sanitize_snippet))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
    }
    if let Ok(err) = resp.json::<PinotHttpErrorBody>()
        && let Some(msg) = err
            .message
            .as_deref()
            .or(err.error.as_deref())
            .map(sanitize_snippet)
            .filter(|s| !s.is_empty())
    {
        return msg;
    }
    sanitize_snippet(&resp.text_lossy())
}

fn decode_pinot_row(columns: &[ColumnInfo], cells: Vec<serde_json::Value>) -> Vec<Value> {
    cells
        .into_iter()
        .enumerate()
        .map(|(i, cell)| {
            let ty = columns.get(i).map(|c| c.data_type.as_str()).unwrap_or("");
            decode_pinot_value(cell, ty)
        })
        .collect()
}

fn decode_pinot_value(cell: serde_json::Value, pinot_type: &str) -> Value {
    if matches!(cell, serde_json::Value::Null) {
        return Value::Null;
    }

    let norm = pinot_type.trim().to_ascii_uppercase();
    match norm.as_str() {
        "INT" | "LONG" => match cell {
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
        "FLOAT" | "DOUBLE" => match cell {
            serde_json::Value::Number(n) => n
                .as_f64()
                .map(Value::Float)
                .unwrap_or_else(|| Value::Text(n.to_string())),
            serde_json::Value::String(s) => parse_pinot_float(&s)
                .map(Value::Float)
                .unwrap_or(Value::Text(s)),
            other => Value::Text(other.to_string()),
        },
        "BOOLEAN" => match cell {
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
        "BYTES" => match cell {
            serde_json::Value::String(s) => match decode_hex_bytes(&s) {
                Some(bytes) => Value::Bytes(bytes),
                None => Value::Text(s),
            },
            other => Value::Text(other.to_string()),
        },
        "JSON" => decode_pinot_json(cell),
        t if t.ends_with("_ARRAY") => decode_pinot_json(cell),
        _ => json_fallback_text(cell),
    }
}

fn parse_pinot_float(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("nan") {
        Some(f64::NAN)
    } else if trimmed.eq_ignore_ascii_case("infinity")
        || trimmed.eq_ignore_ascii_case("+infinity")
        || trimmed.eq_ignore_ascii_case("inf")
        || trimmed.eq_ignore_ascii_case("+inf")
    {
        Some(f64::INFINITY)
    } else if trimmed.eq_ignore_ascii_case("-infinity") || trimmed.eq_ignore_ascii_case("-inf") {
        Some(f64::NEG_INFINITY)
    } else {
        trimmed.parse::<f64>().ok()
    }
}

fn decode_hex_bytes(hex: &str) -> Option<Vec<u8>> {
    let (pairs, rem) = hex.as_bytes().as_chunks::<2>();
    if !rem.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(pairs.len());
    for &[hi_b, lo_b] in pairs {
        let hi = hex_nibble(hi_b)?;
        let lo = hex_nibble(lo_b)?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_pinot_json(cell: serde_json::Value) -> Value {
    match cell {
        other @ (serde_json::Value::Array(_) | serde_json::Value::Object(_)) => Value::Json(other),
        serde_json::Value::String(s) => match serde_json::from_str::<serde_json::Value>(&s) {
            Ok(parsed) => Value::Json(parsed),
            Err(_) => Value::Text(s),
        },
        other => Value::Json(other),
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

fn encode_path_segment(segment: &str) -> String {
    match segment {
        "." => return "%2E".to_string(),
        ".." => return "%2E%2E".to_string(),
        _ => {}
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn map_pinot_table_schema_columns(schema: PinotTableSchema) -> Vec<ColumnInfo> {
    let pk_set: HashSet<String> = schema.primary_key_columns.into_iter().collect();
    let total = schema.dimension_field_specs.len()
        + schema.metric_field_specs.len()
        + schema.date_time_field_specs.len();
    let mut cols = Vec::with_capacity(total);

    for spec in schema
        .dimension_field_specs
        .into_iter()
        .chain(schema.metric_field_specs)
        .chain(schema.date_time_field_specs)
    {
        let mut data_type = spec.data_type.trim().to_string();
        if !spec.single_value_field
            && !data_type.is_empty()
            && !data_type.to_ascii_uppercase().ends_with("_ARRAY")
        {
            data_type.push_str("_ARRAY");
        }
        let is_primary_key = pk_set.contains(&spec.name);
        let nullable = !spec.not_null.unwrap_or(false);
        let default_value = spec.default_null_value.and_then(|v| match v {
            serde_json::Value::Null => None,
            serde_json::Value::String(s) => Some(s),
            other => Some(other.to_string()),
        });
        cols.push(ColumnInfo {
            name: spec.name,
            data_type,
            nullable,
            is_primary_key,
            default_value,
            ..Default::default()
        });
    }
    cols
}

fn sanitize_snippet(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars().take(MAX_ERROR_SNIPPET_CHARS) {
        out.push(if ch.is_control() { ' ' } else { ch });
    }
    let trimmed = out.trim().to_string();
    if raw.chars().nth(MAX_ERROR_SNIPPET_CHARS).is_some() {
        format!("{trimmed}…")
    } else {
        trimmed
    }
}

/// HTTP SQL driver adapter for [`EngineKind::Pinot`].
pub struct PinotDriver {
    broker_http: Arc<MantaHttpClient>,
    controller: Option<PinotControllerClient>,
    auth: PinotAuth,
    username: Option<String>,
    default_database: String,
    tunnel: Mutex<Option<ActiveTunnel>>,
    closed: AtomicBool,
}

impl fmt::Debug for PinotDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinotDriver")
            .field("broker_base_url", &self.broker_http.base_url())
            .field("controller", &self.controller)
            .field("username", &self.username)
            .field("auth", &self.auth)
            .field("default_database", &self.default_database)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish()
    }
}

impl PinotDriver {
    /// Connects to an Apache Pinot broker (and optional validated controller), opening any
    /// configured tunnel and verifying reachability and credentials with `SELECT 1`.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        if cfg.engine != EngineKind::Pinot {
            return Err(MantaError::Unsupported(format!(
                "PinotDriver does not handle engine {:?}",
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
        let port = cfg.port.or(spec.default_port).unwrap_or(DEFAULT_PINOT_PORT);

        let username = cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let (controller_url_raw, auth_mode) = extract_pinot_options(cfg);
        let auth = PinotAuth::resolve(auth_mode, username.as_deref(), secrets)?;

        // Validate controller_url locally before opening any network socket or tunnel.
        let controller = match controller_url_raw {
            Some(raw) => {
                let validated = validate_controller_url(raw)?;
                Some(PinotControllerClient::build(cfg, secrets, &validated)?)
            }
            None => None,
        };

        let default_database = cfg
            .default_database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(spec.implicit_default_database)
            .unwrap_or(DEFAULT_PINOT_DATABASE)
            .to_string();

        let tunnel = ssh.open_for_connection(cfg, secrets, &host, port).await?;
        let tunnel_port = tunnel.as_ref().map(ActiveTunnel::local_port);
        let broker_http = Arc::new(MantaHttpClient::from_config_with_tunnel_port(
            cfg,
            secrets,
            &host,
            port,
            tunnel_port,
        )?);

        let driver = Self {
            broker_http,
            controller,
            auth,
            username,
            default_database,
            tunnel: Mutex::new(tunnel),
            closed: AtomicBool::new(false),
        };
        driver.ping().await?;
        Ok(driver)
    }

    #[cfg(test)]
    fn from_http_client_for_test(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        broker_http: Arc<MantaHttpClient>,
    ) -> Result<Self> {
        let username = cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let (controller_url_raw, auth_mode) = extract_pinot_options(cfg);
        let auth = PinotAuth::resolve(auth_mode, username.as_deref(), secrets)?;
        let controller = match controller_url_raw {
            Some(raw) => {
                let validated = validate_controller_url(raw)?;
                Some(PinotControllerClient::build(cfg, secrets, &validated)?)
            }
            None => None,
        };
        let default_database = cfg
            .default_database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(cfg.engine.spec().implicit_default_database)
            .unwrap_or(DEFAULT_PINOT_DATABASE)
            .to_string();
        Ok(Self {
            broker_http,
            controller,
            auth,
            username,
            default_database,
            tunnel: Mutex::new(None),
            closed: AtomicBool::new(false),
        })
    }

    /// Executes a lightweight `SELECT 1` liveness check against the broker.
    pub async fn ping(&self) -> Result<()> {
        self.ensure_open()?;
        self.execute_broker_sql("SELECT 1", Some(1)).await?;
        Ok(())
    }

    /// No-op cancel (`supports_cancel` is `false` for Pinot).
    pub async fn cancel(&self) -> Result<()> {
        Ok(())
    }

    fn ensure_open(&self) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(MantaError::Connection("connection is closed".into()));
        }
        Ok(())
    }

    fn validate_read_query(&self, sql: &str) -> Result<()> {
        let classification = QueryClassifier::classify(EngineKind::Pinot, sql);
        if classification.kind != StatementKind::Read || classification.statement_count != 1 {
            return Err(MantaError::QueryRejected(format!(
                "Pinot read-only execution rejected a non-read or multi-statement query: {}",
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

    async fn execute_broker_sql(&self, sql: &str, limit: Option<usize>) -> Result<QueryResult> {
        let start = Instant::now();
        let payload = PinotSqlRequest { sql };
        let req = self
            .auth
            .apply(self.broker_http.client().post(self.broker_http.url("/query/sql")))
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .json(&payload);

        let resp = self.broker_http.send_bounded(req, false).await?;
        decode_pinot_response(resp, limit, start.elapsed().as_millis() as u64)
    }

    async fn run_read_internal(&self, sql: &str, limit: Option<usize>) -> Result<QueryResult> {
        self.ensure_open()?;
        self.validate_read_query(sql)?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.execute_broker_sql(clean, limit).await
    }

    async fn introspect_via_controller(
        &self,
        ctrl: &PinotControllerClient,
        db: &str,
        object: Option<&str>,
    ) -> Result<SchemaSummary> {
        let tables_req = self
            .auth
            .apply(ctrl.http.client().get(ctrl.endpoint("/tables")))
            .header(ACCEPT, HeaderValue::from_static("application/json"));
        let tables_resp = ctrl.http.send_bounded(tables_req, true).await?;

        if matches!(
            tables_resp.status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return Err(format_auth_error("Pinot controller", &tables_resp));
        }
        if !tables_resp.is_success() {
            let detail = extract_http_error_detail(&tables_resp);
            return Err(MantaError::Driver(format!(
                "Pinot controller GET /tables failed (HTTP {}): {}",
                tables_resp.status.as_u16(),
                if detail.is_empty() {
                    "empty error response".to_string()
                } else {
                    detail
                }
            )));
        }

        let parsed: PinotTablesResponse = tables_resp.json()?;
        let unique_tables: BTreeSet<String> = parsed
            .tables
            .into_iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();

        let target_tables: Vec<String> = match object {
            Some(target) => {
                if unique_tables.contains(target) {
                    vec![target.to_string()]
                } else {
                    return Err(MantaError::Driver(format!("object not found: {target}")));
                }
            }
            None => unique_tables.into_iter().collect(),
        };

        let mut objects = Vec::with_capacity(target_tables.len());
        for table_name in target_tables {
            let encoded = encode_path_segment(&table_name);
            let schema_url = ctrl.endpoint(&format!("/tables/{encoded}/schema"));
            let schema_req = self
                .auth
                .apply(ctrl.http.client().get(schema_url))
                .header(ACCEPT, HeaderValue::from_static("application/json"));

            let resp = ctrl.http.send_bounded(schema_req, true).await?;
            if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
                return Err(format_auth_error("Pinot controller", &resp));
            }
            let columns = if resp.is_success() {
                resp.json::<PinotTableSchema>()
                    .map(map_pinot_table_schema_columns)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            objects.push(ObjectSchema {
                name: table_name,
                schema: None,
                kind: "table".to_string(),
                columns,
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            });
        }

        Ok(SchemaSummary {
            database: db.to_string(),
            objects,
        })
    }

    async fn introspect_via_broker(&self, db: &str, object: Option<&str>) -> Result<SchemaSummary> {
        let res = match self.run_read_internal("SHOW TABLES", None).await {
            Ok(res) => res,
            Err(MantaError::Driver(msg))
                if object.is_none()
                    && msg.contains("code 150")
                    && msg.contains("Unsupported SQL type") =>
            {
                // Apache Pinot brokers reject `SHOW TABLES` (`SQLParsingError: Unsupported SQL type - DDL`)
                // and do not expose `/tables` without a controller URL. Return an empty schema list
                // so broker-only connections can still run SQL queries cleanly.
                return Ok(SchemaSummary {
                    database: db.to_string(),
                    objects: Vec::new(),
                });
            }
            Err(err) => return Err(err),
        };
        let unique_tables: BTreeSet<String> = res
            .rows
            .into_iter()
            .filter_map(|row| row.into_iter().next())
            .filter_map(|val| match val {
                Value::Null => None,
                other => {
                    let s = other.to_string();
                    let trimmed = s.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                }
            })
            .collect();

        let target_tables: Vec<String> = match object {
            Some(target) => {
                if unique_tables.contains(target) {
                    vec![target.to_string()]
                } else {
                    return Err(MantaError::Driver(format!("object not found: {target}")));
                }
            }
            None => unique_tables.into_iter().collect(),
        };

        let objects = target_tables
            .into_iter()
            .map(|name| ObjectSchema {
                name,
                schema: None,
                kind: "table".to_string(),
                columns: Vec::new(),
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            })
            .collect();

        Ok(SchemaSummary {
            database: db.to_string(),
            objects,
        })
    }
}

#[async_trait]
impl DriverAdapter for PinotDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::Pinot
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
        self.ensure_open()?;
        Ok(vec![self.default_database.clone()])
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        self.ensure_open()?;
        let db = if database.trim().is_empty() {
            self.default_database.as_str()
        } else {
            database.trim()
        };
        match &self.controller {
            Some(ctrl) => self.introspect_via_controller(ctrl, db, object).await,
            None => self.introspect_via_broker(db, object).await,
        }
    }

    async fn referencing_keys(&self, _database: &str, _object: &str) -> Result<Vec<ReferencingKey>> {
        self.ensure_open()?;
        Ok(Vec::new())
    }

    async fn list_routines(&self, _database: &str) -> Result<Vec<RoutineInfo>> {
        self.ensure_open()?;
        Ok(Vec::new())
    }

    async fn routine_definition(
        &self,
        _database: &str,
        _routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        self.ensure_open()?;
        Ok(None)
    }

    async fn view_definition(
        &self,
        _database: &str,
        _schema: Option<&str>,
        _name: &str,
    ) -> Result<Option<String>> {
        self.ensure_open()?;
        Ok(None)
    }

    async fn fetch_page(&self, _database: &str, req: PageRequest) -> Result<QueryResult> {
        self.ensure_open()?;
        let select_sql = build_select_sql_in(
            EngineKind::Pinot,
            None,
            &req.object,
            req.filter.as_deref(),
            &req.sort,
        );
        let mut count_sql = format!(
            "SELECT COUNT(*) FROM {}",
            quote_ident(EngineKind::Pinot, &req.object)
        );
        if let Some(filter) = req.filter.as_deref().filter(|f| !f.trim().is_empty()) {
            count_sql.push_str(&format!(" WHERE ({filter})"));
        }

        // Layer 2 read safety guard: validate both statements locally before pagination or HTTP.
        self.validate_read_query(&select_sql)?;
        self.validate_read_query(&count_sql)?;

        let page_sql = if req.offset == 0 {
            format!("{select_sql} LIMIT {}", req.limit)
        } else {
            format!("{select_sql} LIMIT {} OFFSET {}", req.limit, req.offset)
        };
        let clean_page_sql = Self::prepare_statement_sql(&page_sql)?;
        let clean_count_sql = Self::prepare_statement_sql(&count_sql)?;

        let mut page = self.execute_broker_sql(clean_page_sql, None).await?;
        if let Ok(cnt) = self.execute_broker_sql(clean_count_sql, Some(1)).await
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
                EngineKind::Pinot,
                None,
                &object,
                filter.as_deref(),
                &sort,
            ),
        };
        self.validate_read_query(&sql)?;
        let clean = Self::prepare_statement_sql(&sql)?;

        let result = self.execute_broker_sql(clean, None).await?;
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

    async fn execute_write(&self, _database: &str, _statement: &str) -> Result<QueryResult> {
        Err(MantaError::Unsupported(
            "Apache Pinot SQL broker is read-only; data ingestion is performed via streaming or batch ingestion jobs".into(),
        ))
    }

    async fn apply_edits(
        &self,
        _database: &str,
        _table: &str,
        _edits: &[CellEdit],
    ) -> Result<u64> {
        Err(MantaError::Unsupported(
            "Apache Pinot does not support inline cell editing; SQL broker queries are read-only"
                .into(),
        ))
    }

    async fn apply_mutations(
        &self,
        _database: &str,
        _table: &str,
        _mutations: &[RowMutation],
    ) -> Result<u64> {
        Err(MantaError::Unsupported(
            "Apache Pinot does not support SQL row mutations; SQL broker queries are read-only"
                .into(),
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
            "Apache Pinot does not support SQL row import; use Pinot streaming or batch ingestion jobs"
                .into(),
        ))
    }

    async fn import_sql(
        &self,
        _database: &str,
        _single_transaction: bool,
        _continue_on_error: bool,
        _rx: tokio::sync::mpsc::Receiver<SqlStreamMsg>,
        _progress_tx: tokio::sync::mpsc::Sender<SqlImportProgress>,
    ) -> Result<SqlImportOutcome> {
        Err(MantaError::Unsupported(
            "Apache Pinot does not support SQL script import; SQL broker queries are read-only"
                .into(),
        ))
    }

    async fn execute_script(
        &self,
        _database: &str,
        _statements: &[String],
        _wrap_tx: bool,
        _row_limit: Option<usize>,
    ) -> Result<ScriptRunResult> {
        Err(MantaError::Unsupported(
            "Apache Pinot SQL broker is read-only and does not support multi-statement write scripts"
                .into(),
        ))
    }

    async fn close(&self) -> Result<()> {
        self.closed.store(true, Ordering::SeqCst);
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

    use manta_core::MantaError;
    use manta_core::connection::{EngineOptions, EnvTag, HttpAuthMode};
    use manta_core::driver::{
        DataModel, DriverRegistry, ImportBatchMsg, ImportedRow, RoutineKind, RowErrorPolicy,
        SortDirection, SortSpec, SqlChunk, Value,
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
        body: String,
    }

    impl MockHttpReply {
        fn json(status: &'static str, val: serde_json::Value) -> Self {
            Self {
                status,
                body: val.to_string(),
            }
        }

        fn raw(status: &'static str, body: impl Into<String>) -> Self {
            Self {
                status,
                body: body.into(),
            }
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
                    let resp = format!(
                        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        reply.status,
                        reply.body.len(),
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
            std::env::temp_dir().join("manta-pinot-test-kh"),
        ))
    }

    fn base_cfg(broker_port: u16, controller_url: Option<String>) -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("pinot-test", EngineKind::Pinot, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        cfg.port = Some(broker_port);
        cfg.username = Some("analyst".into());
        cfg.tls.enabled = false;
        cfg.engine_options = Some(EngineOptions::Pinot {
            controller_url,
            auth_mode: HttpAuthMode::None,
        });
        cfg
    }

    #[tokio::test]
    async fn pinot_maps_result_table_and_introspects_with_and_without_controller_url() {
        let (broker_port, broker_rec, broker_srv) = spawn_mock_server(|req| async move {
            assert_eq!(req.method, "POST");
            assert_eq!(req.target, "/query/sql");
            let body = req.body_json();
            let sql = body["sql"].as_str().unwrap_or("");
            match sql {
                "SELECT * FROM \"all_types\"" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": {
                                "columnNames": [
                                    "c_int", "c_long", "c_long_str", "c_float", "c_nan",
                                    "c_inf", "c_double", "c_bool", "c_str", "c_bytes",
                                    "c_bytes_bad", "c_json_str", "c_str_arr", "c_int_arr",
                                    "c_ts", "c_dec", "c_unk", "c_null"
                                ],
                                "columnDataTypes": [
                                    "INT", "LONG", "LONG", "FLOAT", "FLOAT",
                                    "DOUBLE", "DOUBLE", "BOOLEAN", "STRING", "BYTES",
                                    "BYTES", "JSON", "STRING_ARRAY", "INT_ARRAY",
                                    "TIMESTAMP", "BIG_DECIMAL", "CUSTOM_TYPE", "STRING"
                                ]
                            },
                            "rows": [
                                [
                                    42, 9007199254740993_i64, "1234567890123", 1.5, "NaN",
                                    "-Infinity", 3.25, true, "hello", "deadbeef",
                                    "not-hex!", "{\"k\":1}", ["a", "b"], [1, 2],
                                    "2026-12-17 10:00:00.0", "12345.6789", "raw", null
                                ],
                                [
                                    7, 8, "9", 2.0, "Infinity",
                                    "Infinity", 4.5, false, "world", "",
                                    "abc", "[1,2]", ["c"], [3],
                                    "2026-12-17 11:00:00.0", "0.01", 99, null
                                ]
                            ]
                        },
                        "exceptions": [],
                        "numRowsResultSet": 2
                    }),
                ),
                "SELECT * FROM \"empty_result\"" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": null,
                        "exceptions": [],
                        "numRowsResultSet": 0
                    }),
                ),
                "SELECT * FROM \"broken\"" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": null,
                        "exceptions": [
                            { "errorCode": 200, "message": "QueryExecutionError: table broken does not exist" }
                        ],
                        "numRowsResultSet": 0
                    }),
                ),
                "SELECT 1" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": {
                                "columnNames": ["1"],
                                "columnDataTypes": ["INT"]
                            },
                            "rows": [[1]]
                        },
                        "exceptions": [],
                        "numRowsResultSet": 1
                    }),
                ),
                "SHOW TABLES" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": {
                                "columnNames": ["tableName"],
                                "columnDataTypes": ["STRING"]
                            },
                            "rows": [["events"], ["airlineStats"]]
                        },
                        "exceptions": [],
                        "numRowsResultSet": 2
                    }),
                ),
                other => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "exceptions": [{ "errorCode": 150, "message": format!("unexpected sql: {other}") }]
                    }),
                ),
            }
        })
        .await;

        let (ctrl_port, ctrl_rec, ctrl_srv) = spawn_mock_server(|req| async move {
            assert_eq!(req.method, "GET");
            match req.target.as_str() {
                "/tables" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "tables": ["airlineStats", "team/stats", "missingSchema"]
                    }),
                ),
                "/tables/airlineStats/schema" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "schemaName": "airlineStats",
                        "primaryKeyColumns": ["flightId"],
                        "dimensionFieldSpecs": [
                            { "name": "flightId", "dataType": "LONG", "notNull": true },
                            { "name": "tags", "dataType": "STRING", "singleValueField": false },
                            { "name": "carrier", "dataType": "STRING", "defaultNullValue": "UNKNOWN" }
                        ],
                        "metricFieldSpecs": [
                            { "name": "depDelay", "dataType": "DOUBLE" }
                        ],
                        "dateTimeFieldSpecs": [
                            { "name": "ts", "dataType": "TIMESTAMP" }
                        ]
                    }),
                ),
                "/tables/team%2Fstats/schema" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "schemaName": "team/stats",
                        "dimensionFieldSpecs": [
                            { "name": "team", "dataType": "STRING" }
                        ]
                    }),
                ),
                "/tables/missingSchema/schema" => {
                    MockHttpReply::raw("404 Not Found", r#"{"code":404,"error":"schema not found"}"#)
                }
                other => MockHttpReply::raw("404 Not Found", format!("unknown path {other}")),
            }
        })
        .await;

        // 1) Driver WITH controller_url
        let cfg_with_ctrl = base_cfg(broker_port, Some(format!("http://127.0.0.1:{ctrl_port}/")));
        let drv = PinotDriver::connect(&cfg_with_ctrl, &ResolvedSecrets::default(), test_ssh())
            .await
            .unwrap();
        assert_eq!(
            broker_rec
                .lock()
                .unwrap()
                .last()
                .and_then(|r| r.body_json()["sql"].as_str().map(str::to_string)),
            Some("SELECT 1".to_string())
        );

        assert_eq!(drv.engine(), EngineKind::Pinot);
        let caps = drv.capabilities();
        assert_eq!(caps.data_model, DataModel::Tabular);
        assert!(caps.supports_explain);
        assert!(caps.supports_pagination);
        assert!(!caps.supports_cancel);
        assert!(!caps.supports_schemas);
        assert!(!caps.supports_transactions);
        assert!(!caps.supports_inline_edit);
        assert_eq!(drv.list_databases().await.unwrap(), vec!["default".to_string()]);
        drv.cancel().await.unwrap();
        assert!(drv.view_definition("default", None, "v").await.unwrap().is_none());
        assert!(
            drv.routine_definition(
                "default",
                &RoutineInfo {
                    kind: RoutineKind::Function,
                    schema: None,
                    name: "fn1".into(),
                    signature: None,
                    table: None,
                },
            )
            .await
            .unwrap()
            .is_none()
        );
        assert!(drv.list_routines("default").await.unwrap().is_empty());
        assert!(drv.referencing_keys("default", "airlineStats").await.unwrap().is_empty());

        // Typed decoding + trailing semicolon stripping + row limit truncation
        let res = drv
            .execute_read("default", "SELECT * FROM \"all_types\";", None)
            .await
            .unwrap();
        assert_eq!(res.columns.len(), 18);
        assert_eq!(res.rows.len(), 2);
        assert!(!res.truncated);
        let r0 = &res.rows[0];
        assert_eq!(r0[0], Value::Int(42));
        assert_eq!(r0[1], Value::Int(9007199254740993));
        assert_eq!(r0[2], Value::Int(1234567890123));
        assert_eq!(r0[3], Value::Float(1.5));
        assert!(matches!(r0[4], Value::Float(f) if f.is_nan()));
        assert!(matches!(r0[5], Value::Float(f) if f.is_infinite() && f.is_sign_negative()));
        assert_eq!(r0[6], Value::Float(3.25));
        assert_eq!(r0[7], Value::Bool(true));
        assert_eq!(r0[8], Value::Text("hello".into()));
        assert_eq!(r0[9], Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef]));
        assert_eq!(r0[10], Value::Text("not-hex!".into()));
        assert_eq!(r0[11], Value::Json(serde_json::json!({"k": 1})));
        assert_eq!(r0[12], Value::Json(serde_json::json!(["a", "b"])));
        assert_eq!(r0[13], Value::Json(serde_json::json!([1, 2])));
        assert_eq!(r0[14], Value::Text("2026-12-17 10:00:00.0".into()));
        assert_eq!(r0[15], Value::Text("12345.6789".into()));
        assert_eq!(r0[16], Value::Text("raw".into()));
        assert_eq!(r0[17], Value::Null);
        assert_eq!(res.rows[1][9], Value::Bytes(vec![]));

        let limited = drv
            .execute_read("default", "SELECT * FROM \"all_types\"", Some(1))
            .await
            .unwrap();
        assert_eq!(limited.rows.len(), 1);
        assert!(limited.truncated);

        // Missing/null resultTable with empty exceptions -> empty QueryResult
        let empty = drv
            .execute_read("default", "SELECT * FROM \"empty_result\"", None)
            .await
            .unwrap();
        assert!(empty.columns.is_empty());
        assert!(empty.rows.is_empty());

        // Non-empty exceptions on HTTP 200 -> MantaError::Driver containing error code & message
        let err = drv
            .execute_read("default", "SELECT * FROM \"broken\"", None)
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Driver(_)), "got {err:?}");
        let msg = err.to_string();
        assert!(msg.contains("200"), "{msg}");
        assert!(msg.contains("table broken does not exist"), "{msg}");

        // Schema introspection WITH controller_url
        let schema = drv.get_schema("default", None).await.unwrap();
        assert_eq!(schema.database, "default");
        let names: Vec<&str> = schema.objects.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, vec!["airlineStats", "missingSchema", "team/stats"]);

        let airline = schema
            .objects
            .iter()
            .find(|o| o.name == "airlineStats")
            .unwrap();
        assert_eq!(airline.kind, "table");
        assert_eq!(airline.columns.len(), 5);
        assert_eq!(airline.columns[0].name, "flightId");
        assert_eq!(airline.columns[0].data_type, "LONG");
        assert!(airline.columns[0].is_primary_key);
        assert!(!airline.columns[0].nullable);
        assert_eq!(airline.columns[1].name, "tags");
        assert_eq!(airline.columns[1].data_type, "STRING_ARRAY");
        assert_eq!(airline.columns[2].name, "carrier");
        assert_eq!(airline.columns[2].default_value.as_deref(), Some("UNKNOWN"));
        assert_eq!(airline.columns[3].name, "depDelay");
        assert_eq!(airline.columns[3].data_type, "DOUBLE");
        assert_eq!(airline.columns[4].name, "ts");
        assert_eq!(airline.columns[4].data_type, "TIMESTAMP");

        // Graceful fallback when /schema returned 404
        let missing = schema
            .objects
            .iter()
            .find(|o| o.name == "missingSchema")
            .unwrap();
        assert!(missing.columns.is_empty());

        // Percent-encoded table name reached controller
        assert!(
            ctrl_rec
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.target == "/tables/team%2Fstats/schema")
        );

        // Single object filter
        let one = drv.get_schema("default", Some("airlineStats")).await.unwrap();
        assert_eq!(one.objects.len(), 1);
        assert_eq!(one.objects[0].name, "airlineStats");
        let not_found = drv.get_schema("default", Some("nope")).await.unwrap_err();
        assert!(matches!(not_found, MantaError::Driver(_)));

        // 2) Driver WITHOUT controller_url (broker SHOW TABLES fallback)
        let cfg_no_ctrl = base_cfg(broker_port, None);
        let drv_broker_only =
            PinotDriver::connect(&cfg_no_ctrl, &ResolvedSecrets::default(), test_ssh())
                .await
                .unwrap();
        let fallback_schema = drv_broker_only.get_schema("", None).await.unwrap();
        assert_eq!(fallback_schema.database, "default");
        let fb_names: Vec<&str> = fallback_schema
            .objects
            .iter()
            .map(|o| o.name.as_str())
            .collect();
        assert_eq!(fb_names, vec!["airlineStats", "events"]);
        let fb_one = drv_broker_only
            .get_schema("default", Some("events"))
            .await
            .unwrap();
        assert_eq!(fb_one.objects.len(), 1);
        assert_eq!(fb_one.objects[0].name, "events");
        assert!(
            broker_rec
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.body_json()["sql"] == "SHOW TABLES")
        );

        broker_srv.abort();
        ctrl_srv.abort();
    }

    #[tokio::test]
    async fn pinot_rejects_invalid_controller_urls_before_network() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let (broker_port, _, broker_srv) = spawn_mock_server(move |_req| {
            hits_srv.fetch_add(1, Ordering::SeqCst);
            async move {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": { "columnNames": ["1"], "columnDataTypes": ["INT"] },
                            "rows": [[1]]
                        },
                        "exceptions": []
                    }),
                )
            }
        })
        .await;

        let bad_urls = [
            "file:///etc/passwd",
            "ftp://controller.local:9000",
            "http://user:pass@127.0.0.1:9000",
            "http://127.0.0.1:9000/tables?foo=bar",
            "http://127.0.0.1:9000/tables#frag",
            "http://127.0.0.1:9000\r\nX-Evil: 1",
            "not-a-valid-url",
        ];

        for bad in bad_urls {
            let cfg = base_cfg(broker_port, Some(bad.to_string()));
            let err = PinotDriver::connect(&cfg, &ResolvedSecrets::default(), test_ssh())
                .await
                .unwrap_err();
            assert!(
                matches!(err, MantaError::Connection(_)),
                "bad controller_url `{bad}` should fail with Connection error, got {err:?}"
            );
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "invalid controller_url must be rejected before any network traffic"
        );
        broker_srv.abort();
    }

    #[tokio::test]
    async fn pinot_controller_url_preserves_base_path_prefix() {
        let (broker_port, _, broker_srv) = spawn_mock_server(|_req| async move {
            MockHttpReply::json(
                "200 OK",
                serde_json::json!({
                    "resultTable": {
                        "dataSchema": { "columnNames": ["1"], "columnDataTypes": ["INT"] },
                        "rows": [[1]]
                    },
                    "exceptions": []
                }),
            )
        })
        .await;
        let (ctrl_port, ctrl_rec, ctrl_srv) = spawn_mock_server(|req| async move {
            match req.target.as_str() {
                "/pinot-ctrl/tables" => {
                    MockHttpReply::json("200 OK", serde_json::json!({ "tables": ["clicks"] }))
                }
                "/pinot-ctrl/tables/clicks/schema" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "dimensionFieldSpecs": [{ "name": "url", "dataType": "STRING" }]
                    }),
                ),
                other => MockHttpReply::raw("404 Not Found", format!("unexpected {other}")),
            }
        })
        .await;

        let cfg = base_cfg(
            broker_port,
            Some(format!("http://127.0.0.1:{ctrl_port}/pinot-ctrl/")),
        );
        let drv = PinotDriver::connect(&cfg, &ResolvedSecrets::default(), test_ssh())
            .await
            .unwrap();
        let schema = drv.get_schema("default", None).await.unwrap();
        assert_eq!(schema.objects.len(), 1);
        assert_eq!(schema.objects[0].columns.len(), 1);
        assert_eq!(schema.objects[0].columns[0].name, "url");
        let paths: Vec<String> = ctrl_rec
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.target.clone())
            .collect();
        assert_eq!(
            paths,
            vec!["/pinot-ctrl/tables", "/pinot-ctrl/tables/clicks/schema"]
        );

        broker_srv.abort();
        ctrl_srv.abort();
    }

    #[tokio::test]
    async fn pinot_blocks_writes_ddl_and_multistatement_locally_before_http_post() {
        let (broker_port, recorded, broker_srv) = spawn_mock_server(|req| async move {
            let sql = req.body_json()["sql"].as_str().unwrap_or("").to_string();
            MockHttpReply::json(
                "200 OK",
                serde_json::json!({
                    "resultTable": {
                        "dataSchema": { "columnNames": ["sql"], "columnDataTypes": ["STRING"] },
                        "rows": [[sql]]
                    },
                    "exceptions": []
                }),
            )
        })
        .await;

        let cfg = base_cfg(broker_port, None);
        let drv = PinotDriver::connect(&cfg, &ResolvedSecrets::default(), test_ssh())
            .await
            .unwrap();
        let after_ping = recorded.lock().unwrap().len();
        assert_eq!(after_ping, 1);
        assert_eq!(recorded.lock().unwrap()[0].body_json()["sql"], "SELECT 1");

        let blocked_queries = [
            "INSERT INTO events VALUES (1)",
            "DELETE FROM events WHERE id = 1",
            "UPDATE events SET x = 1",
            "DROP TABLE events",
            "CREATE TABLE t (id INT)",
            "SELECT 1; SELECT 2",
            "   ",
        ];
        for sql in blocked_queries {
            let err = drv.execute_read("default", sql, None).await.unwrap_err();
            assert!(
                matches!(err, MantaError::QueryRejected(_)),
                "execute_read must reject `{sql}`, got {err:?}"
            );

            let (tx, _rx) = tokio::sync::mpsc::channel(4);
            let err = drv
                .stream_read("default", ReadSource::Query(sql.to_string()), 10, tx)
                .await
                .unwrap_err();
            assert!(
                matches!(err, MantaError::QueryRejected(_)),
                "stream_read must reject `{sql}`, got {err:?}"
            );
        }

        // Malicious filter injection in fetch_page and stream_read(Object)
        let bad_page = PageRequest {
            object: "events".into(),
            limit: 10,
            offset: 0,
            filter: Some("1=1); DROP TABLE events --".into()),
            sort: vec![],
            include_row_id: false,
            ..Default::default()
        };
        let err = drv.fetch_page("default", bad_page).await.unwrap_err();
        assert!(matches!(err, MantaError::QueryRejected(_)), "got {err:?}");

        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let err = drv
            .stream_read(
                "default",
                ReadSource::Object {
                    object: "events".into(),
                    filter: Some("1=1); DELETE FROM events --".into()),
                    sort: vec![],
                },
                10,
                tx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::QueryRejected(_)), "got {err:?}");

        // Zero additional HTTP requests were made for any blocked query
        assert_eq!(recorded.lock().unwrap().len(), after_ping);

        // EXPLAIN PLAN FOR SELECT is allowed as a read
        let explain = drv
            .execute_read("default", "EXPLAIN PLAN FOR SELECT * FROM events", None)
            .await
            .unwrap();
        assert_eq!(explain.rows.len(), 1);
        assert_eq!(recorded.lock().unwrap().len(), after_ping + 1);

        broker_srv.abort();
    }

    #[tokio::test]
    async fn pinot_read_only_write_and_import_methods_return_unsupported() {
        let (broker_port, _, broker_srv) = spawn_mock_server(|_req| async move {
            MockHttpReply::json(
                "200 OK",
                serde_json::json!({
                    "resultTable": {
                        "dataSchema": { "columnNames": ["1"], "columnDataTypes": ["INT"] },
                        "rows": [[1]]
                    },
                    "exceptions": []
                }),
            )
        })
        .await;

        let drv = PinotDriver::connect(
            &base_cfg(broker_port, None),
            &ResolvedSecrets::default(),
            test_ssh(),
        )
        .await
        .unwrap();

        assert!(matches!(
            drv.execute_write("default", "INSERT INTO t VALUES (1)")
                .await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            drv.execute_script("default", &["SELECT 1".into()], false, None)
                .await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            drv.apply_edits("default", "events", &[]).await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            drv.apply_mutations("default", "events", &[]).await,
            Err(MantaError::Unsupported(_))
        ));

        let (batch_tx, batch_rx) = tokio::sync::mpsc::channel(2);
        let (prog_tx, _prog_rx) = tokio::sync::mpsc::channel(2);
        let _ = batch_tx
            .send(ImportBatchMsg::Batch(vec![ImportedRow {
                row_number: 1,
                values: vec![Value::Int(1)],
            }]))
            .await;
        assert!(matches!(
            drv.import_rows(
                "default",
                RowImportPlan {
                    create_table_sql: None,
                    target_table: "events".into(),
                    columns: vec!["id".into()],
                    on_error: RowErrorPolicy::StopKeep,
                    single_transaction: false,
                },
                batch_rx,
                prog_tx,
            )
            .await,
            Err(MantaError::Unsupported(_))
        ));

        let (sql_tx, sql_rx) = tokio::sync::mpsc::channel(2);
        let (sql_prog_tx, _sql_prog_rx) = tokio::sync::mpsc::channel(2);
        let _ = sql_tx
            .send(SqlStreamMsg::Statement(SqlChunk {
                index: 1,
                line: 1,
                sql: "SELECT 1".into(),
            }))
            .await;
        assert!(matches!(
            drv.import_sql("default", false, false, sql_rx, sql_prog_tx)
                .await,
            Err(MantaError::Unsupported(_))
        ));

        broker_srv.abort();
    }

    #[tokio::test]
    async fn pinot_fetch_page_and_stream_read_work_with_limit_offset_and_chunking() {
        let (broker_port, recorded, broker_srv) = spawn_mock_server(|req| async move {
            let sql = req.body_json()["sql"].as_str().unwrap_or("").to_string();
            if sql == "SELECT 1" {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": { "columnNames": ["1"], "columnDataTypes": ["INT"] },
                            "rows": [[1]]
                        },
                        "exceptions": []
                    }),
                )
            } else if sql == "SHOW TABLES" {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": { "columnNames": ["tableName"], "columnDataTypes": ["STRING"] },
                            "rows": [["events"]]
                        },
                        "exceptions": []
                    }),
                )
            } else if sql.starts_with("SELECT COUNT(*)") {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": { "columnNames": ["cnt"], "columnDataTypes": ["LONG"] },
                            "rows": [[42]]
                        },
                        "exceptions": []
                    }),
                )
            } else {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": {
                                "columnNames": ["id", "name"],
                                "columnDataTypes": ["INT", "STRING"]
                            },
                            "rows": [[1, "a"], [2, "b"], [3, "c"]]
                        },
                        "exceptions": []
                    }),
                )
            }
        })
        .await;

        let drv = PinotDriver::connect(
            &base_cfg(broker_port, None),
            &ResolvedSecrets::default(),
            test_ssh(),
        )
        .await
        .unwrap();

        let page0 = drv
            .fetch_page(
                "default",
                PageRequest {
                    object: "events".into(),
                    limit: 2,
                    offset: 0,
                    filter: Some("status = 'ok'".into()),
                    sort: vec![SortSpec {
                        column: "id".into(),
                        direction: SortDirection::Desc,
                    }],
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page0.total_count, Some(42));

        let page2 = drv
            .fetch_page(
                "default",
                PageRequest {
                    object: "events".into(),
                    limit: 2,
                    offset: 4,
                    filter: None,
                    sort: vec![],
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page2.total_count, Some(42));

        let sqls: Vec<String> = recorded
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.body_json()["sql"].as_str().unwrap_or("").to_string())
            .collect();
        assert_eq!(sqls.first().map(String::as_str), Some("SELECT 1"));
        assert!(
            sqls.iter().any(|s| {
                s == r#"SELECT * FROM "events" WHERE (status = 'ok') ORDER BY "id" DESC LIMIT 2"#
            }),
            "unexpected page0 sqls: {sqls:?}"
        );
        assert!(
            sqls.iter()
                .any(|s| s == r#"SELECT * FROM "events" LIMIT 2 OFFSET 4"#),
            "unexpected page2 sqls: {sqls:?}"
        );

        // stream_read with Object, batch size 2 over 3 rows
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let sent = drv
            .stream_read(
                "default",
                ReadSource::Object {
                    object: "events".into(),
                    filter: None,
                    sort: vec![],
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
        assert!(matches!(&batches[0], ReadBatch::Columns(c) if c.len() == 2));
        assert!(matches!(&batches[1], ReadBatch::Rows(r) if r.len() == 2));
        assert!(matches!(&batches[2], ReadBatch::Rows(r) if r.len() == 1));

        broker_srv.abort();
    }

    #[tokio::test]
    async fn pinot_auth_modes_fallback_401_403_and_secret_redaction() {
        let (broker_port, broker_rec, broker_srv) = spawn_mock_server(|req| async move {
            let auth = req.header("authorization").unwrap_or("").to_string();
            if auth == "Bearer reject-401" {
                return MockHttpReply::raw("401 Unauthorized", r#"{"error":"bad token"}"#);
            }
            if auth == "Bearer reject-403" {
                return MockHttpReply::raw("403 Forbidden", r#"{"error":"forbidden"}"#);
            }
            MockHttpReply::json(
                "200 OK",
                serde_json::json!({
                    "resultTable": {
                        "dataSchema": { "columnNames": ["1"], "columnDataTypes": ["INT"] },
                        "rows": [[1]]
                    },
                    "exceptions": []
                }),
            )
        })
        .await;

        let (ctrl_port, ctrl_rec, ctrl_srv) = spawn_mock_server(|req| async move {
            if req.header("authorization") == Some("Bearer ctrl-401") {
                return MockHttpReply::raw("401 Unauthorized", r#"{"error":"controller denied"}"#);
            }
            MockHttpReply::json("200 OK", serde_json::json!({ "tables": [] }))
        })
        .await;

        // BearerToken + controller receives Authorization header + Debug redaction
        let mut cfg = base_cfg(broker_port, Some(format!("http://127.0.0.1:{ctrl_port}")));
        cfg.engine_options = Some(EngineOptions::Pinot {
            controller_url: Some(format!("http://127.0.0.1:{ctrl_port}")),
            auth_mode: HttpAuthMode::BearerToken,
        });
        let secrets = ResolvedSecrets {
            access_token: Some("super-secret-pinot-jwt".into()),
            ..Default::default()
        };
        let drv = PinotDriver::connect(&cfg, &secrets, test_ssh())
            .await
            .unwrap();
        let dbg = format!("{drv:?}");
        assert!(
            !dbg.contains("super-secret-pinot-jwt"),
            "token leaked in Debug: {dbg}"
        );
        assert!(
            dbg.contains("<redacted>"),
            "expected <redacted> in Debug: {dbg}"
        );

        let _ = drv.get_schema("default", None).await.unwrap();
        assert_eq!(
            broker_rec
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .header("authorization"),
            Some("Bearer super-secret-pinot-jwt")
        );
        assert_eq!(
            ctrl_rec
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .header("authorization"),
            Some("Bearer super-secret-pinot-jwt")
        );

        // HttpAuthMode::None falls back gracefully to password (Basic)
        let mut cfg_none = base_cfg(broker_port, None);
        cfg_none.username = Some("alice".into());
        let pw_secrets = ResolvedSecrets {
            password: Some("my-secret-pw".into()),
            ..Default::default()
        };
        let drv_basic = PinotDriver::connect(&cfg_none, &pw_secrets, test_ssh())
            .await
            .unwrap();
        let dbg_basic = format!("{drv_basic:?}");
        assert!(
            !dbg_basic.contains("my-secret-pw"),
            "password leaked: {dbg_basic}"
        );
        assert!(
            broker_rec
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .header("authorization")
                .unwrap()
                .starts_with("Basic ")
        );

        // 401 & 403 -> MantaError::Auth
        for bad_tok in ["reject-401", "reject-403"] {
            let err = PinotDriver::connect(
                &cfg,
                &ResolvedSecrets {
                    access_token: Some(bad_tok.into()),
                    ..Default::default()
                },
                test_ssh(),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, MantaError::Auth(_)),
                "expected Auth for {bad_tok}, got {err:?}"
            );
        }

        // Missing required BearerToken -> MantaError::Auth
        let err = PinotDriver::connect(&cfg, &ResolvedSecrets::default(), test_ssh())
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Auth(_)), "got {err:?}");

        // Controller 401 during get_schema -> MantaError::Auth
        let drv_ctrl_401 = PinotDriver::connect(
            &cfg,
            &ResolvedSecrets {
                access_token: Some("ctrl-401".into()),
                ..Default::default()
            },
            test_ssh(),
        )
        .await
        .unwrap();
        let ctrl_err = drv_ctrl_401.get_schema("default", None).await.unwrap_err();
        assert!(
            matches!(ctrl_err, MantaError::Auth(_)),
            "expected Auth on controller 401, got {ctrl_err:?}"
        );

        // Explicit Basic mode requires password and rejects control chars / colon in username
        let mut cfg_basic = base_cfg(broker_port, None);
        cfg_basic.engine_options = Some(EngineOptions::Pinot {
            controller_url: None,
            auth_mode: HttpAuthMode::Basic,
        });
        assert!(matches!(
            PinotDriver::connect(&cfg_basic, &ResolvedSecrets::default(), test_ssh()).await,
            Err(MantaError::Auth(_))
        ));
        assert!(matches!(
            PinotDriver::connect(
                &cfg,
                &ResolvedSecrets {
                    access_token: Some("bad\r\ntoken".into()),
                    ..Default::default()
                },
                test_ssh(),
            )
            .await,
            Err(MantaError::Auth(_))
        ));

        broker_srv.abort();
        ctrl_srv.abort();
    }

    #[tokio::test]
    async fn pinot_driver_registry_connects_and_closes() {
        let (broker_port, _, broker_srv) = spawn_mock_server(|_req| async move {
            MockHttpReply::json(
                "200 OK",
                serde_json::json!({
                    "resultTable": {
                        "dataSchema": { "columnNames": ["n"], "columnDataTypes": ["INT"] },
                        "rows": [[7]]
                    },
                    "exceptions": []
                }),
            )
        })
        .await;

        let mut reg = DriverRegistry::new();
        register_builtin_drivers(&mut reg, test_ssh());
        assert!(reg.supports(EngineKind::Pinot));

        let drv = reg
            .connect(base_cfg(broker_port, None), ResolvedSecrets::default())
            .await
            .unwrap();
        assert_eq!(drv.engine(), EngineKind::Pinot);
        let res = drv.execute_read("default", "SELECT 7", None).await.unwrap();
        assert_eq!(res.rows, vec![vec![Value::Int(7)]]);

        drv.close().await.unwrap();
        let closed_err = drv
            .execute_read("default", "SELECT 7", None)
            .await
            .unwrap_err();
        assert!(
            matches!(closed_err, MantaError::Connection(_)),
            "got {closed_err:?}"
        );

        broker_srv.abort();
    }

    #[tokio::test]
    async fn pinot_tunneled_https_preserves_remote_sni_and_host_header() {
        let dir = tempfile::tempdir().unwrap();
        let cert =
            rcgen::generate_simple_self_signed(vec!["pinot.analytics.test".to_string()]).unwrap();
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
        let observed_sni = Arc::new(Mutex::new(None::<String>));
        let observed_host = Arc::new(Mutex::new(None::<String>));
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
                        let sni = tls_stream.get_ref().1.server_name().map(str::to_string);
                        *sni_srv.lock().unwrap() = sni;
                        if let Some(req) = read_http_request(&mut tls_stream).await {
                            *host_srv.lock().unwrap() = req.header("host").map(str::to_string);
                            let body = serde_json::json!({
                                "resultTable": {
                                    "dataSchema": { "columnNames": ["1"], "columnDataTypes": ["INT"] },
                                    "rows": [[1]]
                                },
                                "exceptions": []
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = tls_stream.write_all(resp.as_bytes()).await;
                            let _ = tls_stream.shutdown().await;
                        }
                    }
                });
            }
        });

        let mut cfg = base_cfg(8099, None);
        cfg.host = Some("pinot.analytics.test".into());
        cfg.tls.enabled = true;
        cfg.tls.ca_cert_path = Some(ca_pem_path);

        let http = Arc::new(
            MantaHttpClient::from_config_with_tunnel_port(
                &cfg,
                &ResolvedSecrets::default(),
                "pinot.analytics.test",
                8099,
                Some(tls_port),
            )
            .unwrap(),
        );
        let drv =
            PinotDriver::from_http_client_for_test(&cfg, &ResolvedSecrets::default(), http).unwrap();
        drv.ping().await.unwrap();

        assert_eq!(
            observed_sni.lock().unwrap().as_deref(),
            Some("pinot.analytics.test")
        );
        assert_eq!(
            observed_host.lock().unwrap().as_deref(),
            Some("pinot.analytics.test")
        );
        srv.abort();
    }

    #[test]
    fn encode_path_segment_prevents_dot_segment_traversal_and_preserves_normal_dots() {
        assert_eq!(encode_path_segment("."), "%2E");
        assert_eq!(encode_path_segment(".."), "%2E%2E");
        assert_eq!(encode_path_segment("metrics.v1"), "metrics.v1");
        assert_eq!(encode_path_segment("team/stats"), "team%2Fstats");
    }

    #[tokio::test]
    async fn pinot_handles_explicit_null_arrays_and_defaults_in_broker_and_controller_json() {
        let (broker_port, _, broker_srv) = spawn_mock_server(|req| async move {
            let sql = req.body_json()["sql"].as_str().unwrap_or("").to_string();
            if sql == "SELECT 1" {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": { "columnNames": ["1"], "columnDataTypes": ["INT"] },
                            "rows": [[1]]
                        },
                        "exceptions": []
                    }),
                )
            } else if sql == "SHOW TABLES" {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": { "columnNames": ["tableName"], "columnDataTypes": ["STRING"] },
                            "rows": [["nullable_tbl"]]
                        },
                        "exceptions": null
                    }),
                )
            } else {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": {
                                "columnNames": ["id"],
                                "columnDataTypes": ["LONG"]
                            },
                            "rows": null
                        },
                        "exceptions": null
                    }),
                )
            }
        })
        .await;

        let (ctrl_port, _, ctrl_srv) = spawn_mock_server(|req| async move {
            match req.target.as_str() {
                "/tables" => {
                    MockHttpReply::json("200 OK", serde_json::json!({ "tables": ["nullable_tbl"] }))
                }
                "/tables/nullable_tbl/schema" => MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "schemaName": "nullable_tbl",
                        "primaryKeyColumns": null,
                        "metricFieldSpecs": null,
                        "dateTimeFieldSpecs": null,
                        "dimensionFieldSpecs": [
                            { "name": "id", "dataType": "LONG", "singleValueField": null },
                            { "name": "tags", "dataType": "STRING", "singleValueField": false }
                        ]
                    }),
                ),
                other => MockHttpReply::raw("404 Not Found", format!("unexpected {other}")),
            }
        })
        .await;

        let cfg = base_cfg(broker_port, Some(format!("http://127.0.0.1:{ctrl_port}")));
        let drv = PinotDriver::connect(&cfg, &ResolvedSecrets::default(), test_ssh())
            .await
            .unwrap();

        let res = drv
            .execute_read("default", "SELECT id FROM nullable_tbl", None)
            .await
            .unwrap();
        assert_eq!(res.columns.len(), 1);
        assert!(res.rows.is_empty());

        let schema = drv.get_schema("default", None).await.unwrap();
        assert_eq!(schema.objects.len(), 1);
        let cols = &schema.objects[0].columns;
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].name, "id");
        assert_eq!(cols[0].data_type, "LONG");
        assert!(!cols[0].is_primary_key);
        assert_eq!(cols[1].name, "tags");
        assert_eq!(cols[1].data_type, "STRING_ARRAY");

        broker_srv.abort();
        ctrl_srv.abort();
    }

    #[tokio::test]
    async fn pinot_broker_only_handles_unsupported_show_tables_ddl_error() {
        let (broker_port, _, broker_srv) = spawn_mock_server(|req| async move {
            let sql = req.body_json()["sql"].as_str().unwrap_or("").to_string();
            if sql == "SELECT 1" {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultTable": {
                            "dataSchema": { "columnNames": ["1"], "columnDataTypes": ["INT"] },
                            "rows": [[1]]
                        },
                        "exceptions": []
                    }),
                )
            } else {
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "exceptions": [{
                            "errorCode": 150,
                            "message": "SQLParsingError: Unsupported SQL type - DDL"
                        }],
                        "numRowsResultSet": 0
                    }),
                )
            }
        })
        .await;

        let cfg = base_cfg(broker_port, None);
        let drv = PinotDriver::connect(&cfg, &ResolvedSecrets::default(), test_ssh())
            .await
            .unwrap();

        let schema = drv.get_schema("default", None).await.unwrap();
        assert_eq!(schema.database, "default");
        assert!(schema.objects.is_empty());

        let err = drv
            .get_schema("default", Some("baseballStats"))
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Driver(_)), "{err:?}");

        broker_srv.abort();
    }
}
