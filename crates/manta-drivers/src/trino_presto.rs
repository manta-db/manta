//! Shared Trino and Presto HTTP v1 driver (`/v1/statement` + `nextUri` async polling),
//! with optional SSH/SOCKS5/command tunnel, rustls TLS (`ring`), and cancel-on-drop (`DELETE`).

use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{ConnectionConfig, EngineKind, EngineOptions, HttpAuthMode, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, FailedRow, FailedStatement,
    ImportBatchMsg, ObjectSchema, PageRequest, QueryResult, ReadBatch, ReadSource, RowErrorPolicy,
    RowImportOutcome, RowImportPlan, RowImportProgress, RowMutation, SchemaSummary, ScriptRunResult,
    ScriptStatementOutcome, SqlChunk, SqlImportOutcome, SqlImportProgress, SqlStreamMsg, Value,
    script_sql_preview,
};
use manta_core::{MantaError, Result};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{RequestBuilder, StatusCode, Url};
use serde::Deserialize;

use crate::http::{AsyncCancelGuard, AsyncJobPoller, HttpResponse, MantaHttpClient, PollOutcome};
use crate::sql_util::{build_select_sql_in, quote_ident, quote_qualified};
use crate::ssh::{ActiveTunnel, SshTunnelManager};

const DEFAULT_USERNAME: &str = "manta";
const SOURCE_NAME: &str = "manta";
const CLIENT_INFO: &str = concat!("manta/", env!("CARGO_PKG_VERSION"));
const IMPORT_BATCH_ROWS: usize = 500;
const IMPORT_BATCH_MAX_SQL_BYTES: usize = 512 * 1024;
const MAX_ERROR_SNIPPET_CHARS: usize = 400;

/// Wire header flavor parameterized cleanly within [`TrinoPrestoDriver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(all(feature = "trino", feature = "presto")), allow(dead_code))]
pub(crate) enum TrinoPrestoFlavor {
    Trino,
    Presto,
}

impl TrinoPrestoFlavor {
    fn from_engine(engine: EngineKind) -> Result<Self> {
        match engine {
            #[cfg(feature = "trino")]
            EngineKind::Trino => Ok(Self::Trino),
            #[cfg(not(feature = "trino"))]
            EngineKind::Trino => Err(MantaError::Unsupported(
                "Trino driver support is not enabled in this build".into(),
            )),
            #[cfg(feature = "presto")]
            EngineKind::Presto => Ok(Self::Presto),
            #[cfg(not(feature = "presto"))]
            EngineKind::Presto => Err(MantaError::Unsupported(
                "Presto driver support is not enabled in this build".into(),
            )),
            other => Err(MantaError::Unsupported(format!(
                "TrinoPrestoDriver does not handle engine {other:?}"
            ))),
        }
    }

    const fn engine(self) -> EngineKind {
        match self {
            Self::Trino => EngineKind::Trino,
            Self::Presto => EngineKind::Presto,
        }
    }

    const fn label(self) -> &'static str {
        self.engine().spec().label
    }

    const fn header_user(self) -> HeaderName {
        match self {
            Self::Trino => HeaderName::from_static("x-trino-user"),
            Self::Presto => HeaderName::from_static("x-presto-user"),
        }
    }

    const fn header_catalog(self) -> HeaderName {
        match self {
            Self::Trino => HeaderName::from_static("x-trino-catalog"),
            Self::Presto => HeaderName::from_static("x-presto-catalog"),
        }
    }

    const fn header_schema(self) -> HeaderName {
        match self {
            Self::Trino => HeaderName::from_static("x-trino-schema"),
            Self::Presto => HeaderName::from_static("x-presto-schema"),
        }
    }

    const fn header_source(self) -> HeaderName {
        match self {
            Self::Trino => HeaderName::from_static("x-trino-source"),
            Self::Presto => HeaderName::from_static("x-presto-source"),
        }
    }

    const fn header_client_info(self) -> HeaderName {
        match self {
            Self::Trino => HeaderName::from_static("x-trino-client-info"),
            Self::Presto => HeaderName::from_static("x-presto-client-info"),
        }
    }

    const fn header_set_catalog(self) -> HeaderName {
        match self {
            Self::Trino => HeaderName::from_static("x-trino-set-catalog"),
            Self::Presto => HeaderName::from_static("x-presto-set-catalog"),
        }
    }

    const fn header_set_schema(self) -> HeaderName {
        match self {
            Self::Trino => HeaderName::from_static("x-trino-set-schema"),
            Self::Presto => HeaderName::from_static("x-presto-set-schema"),
        }
    }

    const fn capabilities(self) -> DriverCapabilities {
        match self {
            Self::Trino | Self::Presto => DriverCapabilities {
                data_model: DataModel::Tabular,
                supports_schemas: true,
                supports_transactions: false,
                supports_explain: true,
                supports_cancel: true,
                supports_inline_edit: false,
                supports_pagination: true,
            },
        }
    }
}

#[derive(Clone)]
enum TrinoAuth {
    None,
    Basic { username: String, password: String },
    Bearer { token: String },
}

impl fmt::Debug for TrinoAuth {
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

impl TrinoAuth {
    fn resolve(
        flavor: TrinoPrestoFlavor,
        auth_mode: HttpAuthMode,
        username: &str,
        secrets: &ResolvedSecrets,
    ) -> Result<Self> {
        let token = secrets
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let password = secrets.password.as_deref().filter(|s| !s.is_empty());

        match auth_mode {
            HttpAuthMode::BearerToken => {
                let raw = token
                    .or_else(|| password.map(str::trim).filter(|s| !s.is_empty()))
                    .ok_or_else(|| {
                        MantaError::Auth(format!(
                            "{} BearerToken authentication requires an access token",
                            flavor.label()
                        ))
                    })?;
                validate_bearer_token(flavor, raw)?;
                Ok(Self::Bearer {
                    token: raw.to_string(),
                })
            }
            HttpAuthMode::Basic => {
                let pw = password.ok_or_else(|| {
                    MantaError::Auth(format!(
                        "{} Basic authentication requires a password",
                        flavor.label()
                    ))
                })?;
                validate_basic_credentials(flavor, username, pw)?;
                Ok(Self::Basic {
                    username: username.to_string(),
                    password: pw.to_string(),
                })
            }
            HttpAuthMode::None => {
                if let Some(raw) = token {
                    validate_bearer_token(flavor, raw)?;
                    Ok(Self::Bearer {
                        token: raw.to_string(),
                    })
                } else if let Some(pw) = password {
                    validate_basic_credentials(flavor, username, pw)?;
                    Ok(Self::Basic {
                        username: username.to_string(),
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

fn validate_bearer_token(flavor: TrinoPrestoFlavor, token: &str) -> Result<()> {
    if token.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MantaError::Auth(format!(
            "{} bearer token contains invalid control characters",
            flavor.label()
        )));
    }
    HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
        MantaError::Auth(format!(
            "{} bearer token cannot be encoded in Authorization header",
            flavor.label()
        ))
    })?;
    Ok(())
}

fn validate_basic_credentials(
    flavor: TrinoPrestoFlavor,
    username: &str,
    password: &str,
) -> Result<()> {
    if username.contains(':') || username.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MantaError::Auth(format!(
            "{} username contains invalid characters for Basic authentication",
            flavor.label()
        )));
    }
    if password.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(MantaError::Auth(format!(
            "{} password contains invalid control characters",
            flavor.label()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct OriginValidator {
    expected_scheme: &'static str,
    remote_host: String,
    remote_host_is_ip: bool,
    remote_port: u16,
    tunnel_local_port: Option<u16>,
}

impl OriginValidator {
    fn new(
        tls_enabled: bool,
        remote_host: &str,
        remote_port: u16,
        tunnel_local_port: Option<u16>,
    ) -> Self {
        let unbracketed = unbracket_host(remote_host).to_ascii_lowercase();
        let remote_host_is_ip = unbracketed.parse::<IpAddr>().is_ok();
        Self {
            expected_scheme: if tls_enabled { "https" } else { "http" },
            remote_host: unbracketed,
            remote_host_is_ip,
            remote_port,
            tunnel_local_port,
        }
    }

    fn validate_and_rewrite(&self, raw_next_uri: &str, http: &MantaHttpClient) -> Result<String> {
        let raw = raw_next_uri.trim();
        if raw.is_empty()
            || raw
                .bytes()
                .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
        {
            return Err(MantaError::Driver(
                "rejected empty or malformed nextUri from coordinator".into(),
            ));
        }

        if raw.starts_with('/') {
            if raw.starts_with("//") {
                return Err(MantaError::Driver(
                    "rejected protocol-relative nextUri from coordinator".into(),
                ));
            }
            let parsed = Url::parse(&format!("http://placeholder.invalid{raw}")).map_err(|e| {
                MantaError::Driver(format!("invalid relative nextUri from coordinator: {e}"))
            })?;
            return Ok(http.url(&path_and_query(&parsed)));
        }

        let url = Url::parse(raw).map_err(|e| {
            MantaError::Driver(format!("invalid nextUri from coordinator: {e}"))
        })?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(MantaError::Driver(
                "rejected nextUri containing embedded credentials".into(),
            ));
        }
        if url.scheme() != self.expected_scheme {
            return Err(MantaError::Driver(format!(
                "rejected nextUri with mismatched scheme '{}' (expected '{}')",
                url.scheme(),
                self.expected_scheme
            )));
        }

        let parsed_host = url
            .host_str()
            .map(unbracket_host)
            .filter(|h| !h.is_empty())
            .ok_or_else(|| MantaError::Driver("rejected nextUri missing host".into()))?;
        let parsed_port = url.port_or_known_default();

        let matches_remote = hosts_equal(parsed_host, &self.remote_host)
            && (parsed_port == Some(self.remote_port)
                || (self.tunnel_local_port.is_some()
                    && !self.remote_host_is_ip
                    && parsed_port == default_port_for_scheme(self.expected_scheme)));
        let matches_tunnel = self
            .tunnel_local_port
            .is_some_and(|lp| is_loopback_host(parsed_host) && parsed_port == Some(lp));

        if !(matches_remote || matches_tunnel) {
            return Err(MantaError::Driver(format!(
                "rejected cross-origin nextUri ({}://{}:{:?})",
                url.scheme(),
                parsed_host,
                parsed_port
            )));
        }

        Ok(http.url(&path_and_query(&url)))
    }
}

fn unbracket_host(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    }
}

fn hosts_equal(a: &str, b: &str) -> bool {
    if let (Ok(ip_a), Ok(ip_b)) = (a.parse::<IpAddr>(), b.parse::<IpAddr>()) {
        ip_a == ip_b
    } else {
        a.eq_ignore_ascii_case(b)
    }
}

fn is_loopback_host(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        ip.is_loopback()
    } else {
        host.eq_ignore_ascii_case("localhost")
    }
}

fn path_and_query(url: &Url) -> String {
    let mut out = url.path().to_string();
    if let Some(q) = url.query() {
        out.push('?');
        out.push_str(q);
    }
    out
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrinoColumn {
    name: String,
    #[serde(rename = "type", default)]
    data_type: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrinoQueryError {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    sql_state: Option<String>,
    #[serde(default)]
    error_code: Option<i64>,
    #[serde(default)]
    error_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrinoQueryResults {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    next_uri: Option<String>,
    #[serde(default)]
    columns: Option<Vec<TrinoColumn>>,
    #[serde(default)]
    data: Option<Vec<Vec<serde_json::Value>>>,
    #[serde(default)]
    error: Option<TrinoQueryError>,
    #[serde(default)]
    update_count: Option<u64>,
}

type CancelUriSlot = Arc<Mutex<Option<String>>>;
type ActiveQueryMap = Arc<Mutex<HashMap<String, CancelUriSlot>>>;

#[derive(Clone)]
struct StatementClient {
    flavor: TrinoPrestoFlavor,
    http: Arc<MantaHttpClient>,
    auth: TrinoAuth,
    username: String,
    origin: OriginValidator,
    poller: AsyncJobPoller,
    active_queries: ActiveQueryMap,
    cancels_fired: Arc<AtomicU64>,
}

struct DecodedPage {
    results: TrinoQueryResults,
    set_catalog: Option<String>,
    set_schema: Option<String>,
}

struct StatementOutput {
    result: QueryResult,
    set_catalog: Option<String>,
    set_schema: Option<String>,
}

impl StatementClient {
    fn base_headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(
            self.flavor.header_user(),
            HeaderValue::from_str(&self.username).map_err(|_| {
                MantaError::Auth(format!(
                    "{} username contains invalid HTTP header characters",
                    self.flavor.label()
                ))
            })?,
        );
        headers.insert(
            self.flavor.header_source(),
            HeaderValue::from_static(SOURCE_NAME),
        );
        headers.insert(
            self.flavor.header_client_info(),
            HeaderValue::from_static(CLIENT_INFO),
        );
        Ok(headers)
    }

    fn post_headers(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
    ) -> Result<HeaderMap> {
        let mut headers = self.base_headers()?;
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        if let Some(cat) = catalog.map(str::trim).filter(|s| !s.is_empty()) {
            let cat_val = HeaderValue::from_str(cat).map_err(|_| {
                MantaError::Driver(format!(
                    "{} catalog name contains invalid HTTP header characters",
                    self.flavor.label()
                ))
            })?;
            headers.insert(self.flavor.header_catalog(), cat_val);

            // Trino/Presto reject X-*-Schema when X-*-Catalog is not also set.
            if let Some(sch) = schema.map(str::trim).filter(|s| !s.is_empty()) {
                let sch_val = HeaderValue::from_str(sch).map_err(|_| {
                    MantaError::Driver(format!(
                        "{} schema name contains invalid HTTP header characters",
                        self.flavor.label()
                    ))
                })?;
                headers.insert(self.flavor.header_schema(), sch_val);
            }
        }
        Ok(headers)
    }

    async fn post_statement(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
    ) -> Result<DecodedPage> {
        let headers = self.post_headers(catalog, schema)?;
        let req = self
            .auth
            .apply(self.http.client().post(self.http.url("/v1/statement")))
            .headers(headers)
            .body(sql.to_string());
        let resp = self.http.send_bounded(req, false).await?;
        self.decode_page_response(resp)
    }

    async fn get_next_page(&self, validated_uri: &str) -> Result<DecodedPage> {
        let headers = self.base_headers()?;
        let req = self
            .auth
            .apply(self.http.client().get(validated_uri))
            .headers(headers);
        let resp = self.http.send_bounded(req, true).await?;
        self.decode_page_response(resp)
    }

    fn decode_page_response(&self, resp: HttpResponse) -> Result<DecodedPage> {
        let set_catalog = header_str(&resp.headers, self.flavor.header_set_catalog());
        let set_schema = header_str(&resp.headers, self.flavor.header_set_schema());

        if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            let snippet = sanitize_snippet(&resp.text_lossy());
            let detail = if snippet.is_empty() {
                format!("HTTP {}", resp.status.as_u16())
            } else {
                format!("HTTP {}: {snippet}", resp.status.as_u16())
            };
            return Err(MantaError::Auth(format!(
                "{} authentication failed ({detail})",
                self.flavor.label()
            )));
        }

        if !resp.is_success() {
            if let Ok(parsed) = resp.json::<TrinoQueryResults>()
                && let Some(err) = parsed.error.as_ref()
            {
                return Err(map_trino_error(self.flavor, err));
            }
            let snippet = sanitize_snippet(&resp.text_lossy());
            return Err(MantaError::Driver(format!(
                "{} HTTP {}: {}",
                self.flavor.label(),
                resp.status.as_u16(),
                if snippet.is_empty() {
                    "empty error response".to_string()
                } else {
                    snippet
                }
            )));
        }

        let parsed: TrinoQueryResults = resp.json()?;
        if let Some(err) = parsed.error.as_ref() {
            return Err(map_trino_error(self.flavor, err));
        }
        Ok(DecodedPage {
            results: parsed,
            set_catalog,
            set_schema,
        })
    }

    async fn send_delete(&self, validated_uri: &str) {
        send_delete_with(
            &self.http,
            &self.auth,
            &self.username,
            self.flavor,
            validated_uri,
            &self.cancels_fired,
        )
        .await;
    }

    fn register_active(&self, query_id: Option<&str>, cancel_uri: &CancelUriSlot) {
        if let Some(qid) = query_id {
            self.active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(qid.to_string(), cancel_uri.clone());
        }
    }

    fn untrack_active(&self, query_id: Option<&str>) {
        if let Some(qid) = query_id {
            self.active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(qid);
        }
    }

    fn make_cancel_guard(
        &self,
        cancel_uri: CancelUriSlot,
        query_id: Option<String>,
    ) -> AsyncCancelGuard {
        let http = self.http.clone();
        let auth = self.auth.clone();
        let username = self.username.clone();
        let flavor = self.flavor;
        let active_queries = self.active_queries.clone();
        let cancels_fired = self.cancels_fired.clone();

        AsyncCancelGuard::new(move || async move {
            let uri = cancel_uri.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(qid) = query_id.as_deref() {
                active_queries
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(qid);
            }
            if let Some(uri) = uri {
                send_delete_with(&http, &auth, &username, flavor, &uri, &cancels_fired).await;
            }
        })
    }

    fn arm_cancel_slot(
        &self,
        next_uri: &Option<String>,
        query_id: Option<&str>,
    ) -> (CancelUriSlot, AsyncCancelGuard) {
        let cancel_uri: CancelUriSlot = Arc::new(Mutex::new(next_uri.clone()));
        let guard = if next_uri.is_some() {
            self.register_active(query_id, &cancel_uri);
            self.make_cancel_guard(cancel_uri.clone(), query_id.map(str::to_string))
        } else {
            AsyncCancelGuard::disarmed()
        };
        (cancel_uri, guard)
    }

    async fn cancel_slot(
        &self,
        cancel_uri: &CancelUriSlot,
        query_id: Option<&str>,
        guard: &mut AsyncCancelGuard,
    ) {
        let uri = cancel_uri.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.untrack_active(query_id);
        if let Some(uri) = uri {
            self.send_delete(&uri).await;
        }
        guard.finish();
    }

    async fn execute_buffered(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        self.execute_buffered_with_meta(catalog, schema, sql, limit)
            .await
            .map(|o| o.result)
    }

    async fn execute_buffered_with_meta(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<StatementOutput> {
        let start = Instant::now();
        let decoded1 = self.post_statement(catalog, schema, sql).await?;
        let mut set_catalog = decoded1.set_catalog;
        let mut set_schema = decoded1.set_schema;
        let page1 = decoded1.results;
        let query_id = page1.id.clone();

        let next_uri = match page1.next_uri.as_deref() {
            Some(raw) => Some(self.origin.validate_and_rewrite(raw, &self.http)?),
            None => None,
        };

        // Arm cancel slot + guard immediately once next_uri exists so any cancellation works early.
        let (cancel_uri, mut guard) = self.arm_cancel_slot(&next_uri, query_id.as_deref());

        let mut columns: Vec<ColumnInfo> = Vec::new();
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut truncated = false;
        let rows_affected = page1.update_count.unwrap_or(0);

        merge_columns(&mut columns, page1.columns.as_deref());
        if let Some(data) = page1.data {
            append_rows(&columns, data, limit, &mut rows, &mut truncated);
        }

        if truncated {
            self.cancel_slot(&cancel_uri, query_id.as_deref(), &mut guard)
                .await;
            return Ok(StatementOutput {
                result: QueryResult {
                    columns,
                    rows,
                    rows_affected,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    truncated,
                    total_count: None,
                    row_ids: Vec::new(),
                },
                set_catalog,
                set_schema,
            });
        }

        let Some(first_next) = next_uri else {
            guard.finish();
            self.untrack_active(query_id.as_deref());
            return Ok(StatementOutput {
                result: QueryResult {
                    columns,
                    rows,
                    rows_affected,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    truncated,
                    total_count: None,
                    row_ids: Vec::new(),
                },
                set_catalog,
                set_schema,
            });
        };

        #[derive(Default)]
        struct PollState {
            next_uri: String,
            columns: Vec<ColumnInfo>,
            rows: Vec<Vec<Value>>,
            truncated: bool,
            rows_affected: u64,
            set_catalog: Option<String>,
            set_schema: Option<String>,
        }

        let initial = PollState {
            next_uri: first_next,
            columns,
            rows,
            truncated,
            rows_affected,
            set_catalog: set_catalog.take(),
            set_schema: set_schema.take(),
        };

        let client = self.clone();
        let qid_for_poll = query_id.clone();
        let final_state = self
            .poller
            .poll_with_state(initial, guard, move |state| {
                let client = client.clone();
                let cancel_uri = cancel_uri.clone();
                let qid = qid_for_poll.clone();
                Box::pin(async move {
                    let decoded = match client.get_next_page(&state.next_uri).await {
                        Ok(p) => p,
                        Err(e) => {
                            *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) = None;
                            client.untrack_active(qid.as_deref());
                            return Err(e);
                        }
                    };
                    if let Some(c) = decoded.set_catalog {
                        state.set_catalog = Some(c);
                    }
                    if let Some(s) = decoded.set_schema {
                        state.set_schema = Some(s);
                    }
                    let page = decoded.results;

                    if let Some(uc) = page.update_count {
                        state.rows_affected = uc;
                    }
                    merge_columns(&mut state.columns, page.columns.as_deref());

                    let had_rows = page.data.as_ref().is_some_and(|d| !d.is_empty());
                    if let Some(data) = page.data {
                        append_rows(
                            &state.columns,
                            data,
                            limit,
                            &mut state.rows,
                            &mut state.truncated,
                        );
                    }

                    let validated_next = match page.next_uri.as_deref() {
                        Some(raw) => match client.origin.validate_and_rewrite(raw, &client.http) {
                            Ok(u) => Some(u),
                            Err(e) => {
                                *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) = None;
                                client.untrack_active(qid.as_deref());
                                return Err(e);
                            }
                        },
                        None => None,
                    };

                    if state.truncated {
                        *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) = None;
                        client.untrack_active(qid.as_deref());
                        if let Some(uri) = validated_next.as_deref() {
                            client.send_delete(uri).await;
                        }
                        return Ok(PollOutcome::Complete(std::mem::take(state)));
                    }

                    match validated_next {
                        Some(next) => {
                            *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) =
                                Some(next.clone());
                            state.next_uri = next;
                            if had_rows {
                                Ok(PollOutcome::Continue)
                            } else {
                                Ok(PollOutcome::Pending)
                            }
                        }
                        None => {
                            *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) = None;
                            client.untrack_active(qid.as_deref());
                            Ok(PollOutcome::Complete(std::mem::take(state)))
                        }
                    }
                })
            })
            .await?;

        Ok(StatementOutput {
            result: QueryResult {
                columns: final_state.columns,
                rows: final_state.rows,
                rows_affected: final_state.rows_affected,
                execution_time_ms: start.elapsed().as_millis() as u64,
                truncated: final_state.truncated,
                total_count: None,
                row_ids: Vec::new(),
            },
            set_catalog: final_state.set_catalog,
            set_schema: final_state.set_schema,
        })
    }

    async fn stream_statement(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        let batch = batch.max(1);
        let page1 = self.post_statement(catalog, schema, sql).await?.results;
        let query_id = page1.id.clone();

        let next_uri = match page1.next_uri.as_deref() {
            Some(raw) => Some(self.origin.validate_and_rewrite(raw, &self.http)?),
            None => None,
        };

        // Arm cancel_uri, active query tracking, and AsyncCancelGuard BEFORE any tx.send await
        // so aborting a stream parked on a full bounded channel on page 1 still fires DELETE.
        let (cancel_uri, mut guard) = self.arm_cancel_slot(&next_uri, query_id.as_deref());

        let mut columns: Vec<ColumnInfo> = Vec::new();
        let mut sent_columns = false;
        let mut sent_rows = 0u64;
        let mut pending_rows: Vec<Vec<Value>> = Vec::with_capacity(batch);

        merge_columns(&mut columns, page1.columns.as_deref());
        if !columns.is_empty() {
            sent_columns = true;
            if tx.send(ReadBatch::Columns(columns.clone())).await.is_err() {
                self.cancel_slot(&cancel_uri, query_id.as_deref(), &mut guard)
                    .await;
                return Ok(0);
            }
        }

        if let Some(data) = page1.data
            && !emit_stream_page(
                &tx,
                &columns,
                &mut sent_columns,
                &mut pending_rows,
                &mut sent_rows,
                batch,
                data,
            )
            .await
        {
            self.cancel_slot(&cancel_uri, query_id.as_deref(), &mut guard)
                .await;
            return Ok(sent_rows);
        }

        let Some(first_next) = next_uri else {
            guard.finish();
            if !sent_columns {
                let _ = tx.send(ReadBatch::Columns(columns)).await;
            }
            if !pending_rows.is_empty() {
                let n = pending_rows.len() as u64;
                if tx.send(ReadBatch::Rows(pending_rows)).await.is_ok() {
                    sent_rows += n;
                }
            }
            self.untrack_active(query_id.as_deref());
            return Ok(sent_rows);
        };

        struct StreamState {
            next_uri: String,
            columns: Vec<ColumnInfo>,
            sent_columns: bool,
            sent_rows: u64,
            pending_rows: Vec<Vec<Value>>,
        }

        let initial = StreamState {
            next_uri: first_next,
            columns,
            sent_columns,
            sent_rows,
            pending_rows,
        };

        let client = self.clone();
        let qid_for_poll = query_id.clone();
        self.poller
            .poll_with_state(initial, guard, move |state| {
                let client = client.clone();
                let cancel_uri = cancel_uri.clone();
                let qid = qid_for_poll.clone();
                let tx = tx.clone();
                Box::pin(async move {
                    let page = match client.get_next_page(&state.next_uri).await {
                        Ok(p) => p.results,
                        Err(e) => {
                            *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) = None;
                            client.untrack_active(qid.as_deref());
                            return Err(e);
                        }
                    };

                    let validated_next = match page.next_uri.as_deref() {
                        Some(raw) => match client.origin.validate_and_rewrite(raw, &client.http) {
                            Ok(u) => Some(u),
                            Err(e) => {
                                *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) = None;
                                client.untrack_active(qid.as_deref());
                                return Err(e);
                            }
                        },
                        None => None,
                    };

                    merge_columns(&mut state.columns, page.columns.as_deref());
                    if !state.sent_columns && !state.columns.is_empty() {
                        state.sent_columns = true;
                        if tx.send(ReadBatch::Columns(state.columns.clone())).await.is_err() {
                            *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) = None;
                            client.untrack_active(qid.as_deref());
                            if let Some(uri) = validated_next.as_deref() {
                                client.send_delete(uri).await;
                            }
                            return Ok(PollOutcome::Complete(state.sent_rows));
                        }
                    }

                    let had_rows = page.data.as_ref().is_some_and(|d| !d.is_empty());
                    if let Some(data) = page.data
                        && !emit_stream_page(
                            &tx,
                            &state.columns,
                            &mut state.sent_columns,
                            &mut state.pending_rows,
                            &mut state.sent_rows,
                            batch,
                            data,
                        )
                        .await
                    {
                        *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) = None;
                        client.untrack_active(qid.as_deref());
                        if let Some(uri) = validated_next.as_deref() {
                            client.send_delete(uri).await;
                        }
                        return Ok(PollOutcome::Complete(state.sent_rows));
                    }

                    match validated_next {
                        Some(next) => {
                            *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) =
                                Some(next.clone());
                            state.next_uri = next;
                            if had_rows {
                                Ok(PollOutcome::Continue)
                            } else {
                                Ok(PollOutcome::Pending)
                            }
                        }
                        None => {
                            if !state.sent_columns {
                                let cols = std::mem::take(&mut state.columns);
                                let _ = tx.send(ReadBatch::Columns(cols)).await;
                            }
                            if !state.pending_rows.is_empty() {
                                let rem = std::mem::take(&mut state.pending_rows);
                                let n = rem.len() as u64;
                                if tx.send(ReadBatch::Rows(rem)).await.is_ok() {
                                    state.sent_rows += n;
                                }
                            }
                            *cancel_uri.lock().unwrap_or_else(|x| x.into_inner()) = None;
                            client.untrack_active(qid.as_deref());
                            Ok(PollOutcome::Complete(state.sent_rows))
                        }
                    }
                })
            })
            .await
    }
}

fn header_str(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

async fn emit_stream_page(
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
    columns: &[ColumnInfo],
    sent_columns: &mut bool,
    pending_rows: &mut Vec<Vec<Value>>,
    sent_rows: &mut u64,
    batch: usize,
    data: Vec<Vec<serde_json::Value>>,
) -> bool {
    if data.is_empty() {
        return true;
    }
    if !*sent_columns {
        *sent_columns = true;
        if tx.send(ReadBatch::Columns(columns.to_vec())).await.is_err() {
            return false;
        }
    }
    for raw_row in data {
        pending_rows.push(decode_row(columns, raw_row));
        if pending_rows.len() >= batch {
            let chunk = std::mem::replace(pending_rows, Vec::with_capacity(batch));
            let n = chunk.len() as u64;
            if tx.send(ReadBatch::Rows(chunk)).await.is_err() {
                return false;
            }
            *sent_rows += n;
        }
    }
    true
}

async fn send_delete_with(
    http: &MantaHttpClient,
    auth: &TrinoAuth,
    username: &str,
    flavor: TrinoPrestoFlavor,
    validated_uri: &str,
    cancels_fired: &AtomicU64,
) {
    cancels_fired.fetch_add(1, Ordering::SeqCst);
    let mut req = auth.apply(http.client().delete(validated_uri));
    if let Ok(user_val) = HeaderValue::from_str(username) {
        req = req.header(flavor.header_user(), user_val);
    }
    let _ = http.send_bounded(req, true).await;
}

fn map_trino_error(flavor: TrinoPrestoFlavor, err: &TrinoQueryError) -> MantaError {
    let name_upper = err.error_name.as_deref().unwrap_or("").to_ascii_uppercase();
    let is_auth = err.sql_state.as_deref().is_some_and(|s| s.starts_with("28"))
        || name_upper.contains("AUTHENTICATION")
        || name_upper.contains("AUTHORIZATION")
        || matches!(name_upper.as_str(), "ACCESS_DENIED" | "PERMISSION_DENIED");
    let code_part = match (err.error_name.as_deref(), err.error_code) {
        (Some(name), Some(code)) => format!(" ({name} / code {code})"),
        (Some(name), None) => format!(" ({name})"),
        (None, Some(code)) => format!(" (code {code})"),
        (None, None) => String::new(),
    };
    let msg = sanitize_snippet(err.message.as_deref().unwrap_or("query failed"));
    let full = format!("{}{code_part}: {msg}", flavor.label());
    if is_auth {
        MantaError::Auth(full)
    } else {
        MantaError::Driver(full)
    }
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

fn merge_columns(dst: &mut Vec<ColumnInfo>, src: Option<&[TrinoColumn]>) {
    if dst.is_empty()
        && let Some(cols) = src
        && !cols.is_empty()
    {
        *dst = cols
            .iter()
            .map(|c| ColumnInfo {
                name: c.name.clone(),
                data_type: c.data_type.clone(),
                nullable: true,
                ..Default::default()
            })
            .collect();
    }
}

fn append_rows(
    columns: &[ColumnInfo],
    data: Vec<Vec<serde_json::Value>>,
    limit: Option<usize>,
    rows: &mut Vec<Vec<Value>>,
    truncated: &mut bool,
) {
    for raw_row in data {
        if limit.is_some_and(|l| rows.len() >= l) {
            *truncated = true;
            break;
        }
        rows.push(decode_row(columns, raw_row));
    }
}

fn decode_row(columns: &[ColumnInfo], raw_row: Vec<serde_json::Value>) -> Vec<Value> {
    raw_row
        .into_iter()
        .enumerate()
        .map(|(i, cell)| {
            let ty = columns.get(i).map(|c| c.data_type.as_str()).unwrap_or("");
            decode_trino_value(cell, ty)
        })
        .collect()
}

fn decode_trino_value(cell: serde_json::Value, trino_type: &str) -> Value {
    if matches!(cell, serde_json::Value::Null) {
        return Value::Null;
    }
    let base_type = trino_type
        .split('(')
        .next()
        .unwrap_or(trino_type)
        .trim()
        .to_ascii_lowercase();

    match base_type.as_str() {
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
            other => Value::Json(other),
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
            other => decode_untyped_json(other),
        },
        "double" | "real" | "float" => match cell {
            serde_json::Value::Number(n) => n
                .as_f64()
                .map(Value::Float)
                .unwrap_or_else(|| Value::Text(n.to_string())),
            serde_json::Value::String(s) => s
                .trim()
                .parse::<f64>()
                .map(Value::Float)
                .unwrap_or(Value::Text(s)),
            other => decode_untyped_json(other),
        },
        "varbinary" => match cell {
            serde_json::Value::String(s) => decode_base64(&s)
                .map(Value::Bytes)
                .unwrap_or(Value::Text(s)),
            other => decode_untyped_json(other),
        },
        "json" => match cell {
            serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(&s)
                .map(Value::Json)
                .unwrap_or(Value::Text(s)),
            other => Value::Json(other),
        },
        _ => decode_untyped_json(cell),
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

fn decode_base64(input: &str) -> std::result::Result<Vec<u8>, ()> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if clean.len() % 4 == 1 {
        return Err(());
    }
    let pad = clean.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 || (pad > 0 && !clean.len().is_multiple_of(4)) {
        return Err(());
    }
    let unpadded_len = clean.len() - pad;
    if clean[..unpadded_len].contains(&b'=') {
        return Err(());
    }

    let val = |b: u8| -> std::result::Result<u32, ()> {
        match b {
            b'A'..=b'Z' => Ok(u32::from(b - b'A')),
            b'a'..=b'z' => Ok(u32::from(b - b'a') + 26),
            b'0'..=b'9' => Ok(u32::from(b - b'0') + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(()),
        }
    };

    let mut out = Vec::with_capacity((clean.len() * 3) / 4);
    for chunk in clean[..unpadded_len].chunks(4) {
        match chunk.len() {
            4 => {
                let n = (val(chunk[0])? << 18)
                    | (val(chunk[1])? << 12)
                    | (val(chunk[2])? << 6)
                    | val(chunk[3])?;
                out.push((n >> 16) as u8);
                out.push((n >> 8) as u8);
                out.push(n as u8);
            }
            3 => {
                let n = (val(chunk[0])? << 18) | (val(chunk[1])? << 12) | (val(chunk[2])? << 6);
                out.push((n >> 16) as u8);
                out.push((n >> 8) as u8);
            }
            2 => {
                let n = (val(chunk[0])? << 18) | (val(chunk[1])? << 12);
                out.push((n >> 16) as u8);
            }
            _ => return Err(()),
        }
    }
    Ok(out)
}

/// Shared HTTP v1 driver adapter for [`EngineKind::Trino`] and [`EngineKind::Presto`].
pub struct TrinoPrestoDriver {
    engine: EngineKind,
    flavor: TrinoPrestoFlavor,
    client: StatementClient,
    default_catalog: Option<String>,
    default_schema: Option<String>,
    tunnel: Mutex<Option<ActiveTunnel>>,
    closed: AtomicBool,
}

impl fmt::Debug for TrinoPrestoDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrinoPrestoDriver")
            .field("engine", &self.engine)
            .field("flavor", &self.flavor)
            .field("base_url", &self.client.http.base_url())
            .field("username", &self.client.username)
            .field("auth", &self.client.auth)
            .field("default_catalog", &self.default_catalog)
            .field("default_schema", &self.default_schema)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish()
    }
}

impl TrinoPrestoDriver {
    /// Connects to a Trino or Presto coordinator, opening any configured tunnel and verifying
    /// reachability and credentials with `SELECT 1`.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let flavor = TrinoPrestoFlavor::from_engine(cfg.engine)?;
        let spec = cfg.engine.spec();
        let host = cfg
            .host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(spec.default_host)
            .unwrap_or("127.0.0.1")
            .to_string();
        let port = cfg.port.or(spec.default_port).unwrap_or(8080);

        let username = cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_USERNAME)
            .to_string();

        let (opt_catalog, opt_schema, auth_mode) = extract_trino_presto_options(cfg);
        let auth = TrinoAuth::resolve(flavor, auth_mode, &username, secrets)?;

        let (default_catalog, default_schema) =
            resolve_catalog_and_schema(opt_catalog, opt_schema, cfg.default_database.as_deref());

        let tunnel = ssh.open_for_connection(cfg, secrets, &host, port).await?;
        let tunnel_port = tunnel.as_ref().map(ActiveTunnel::local_port);
        let http = Arc::new(MantaHttpClient::from_config_with_tunnel_port(
            cfg,
            secrets,
            &host,
            port,
            tunnel_port,
        )?);

        let origin = OriginValidator::new(cfg.tls.enabled, &host, port, tunnel_port);
        let client = StatementClient {
            flavor,
            http,
            auth,
            username,
            origin,
            poller: AsyncJobPoller::new(),
            active_queries: Arc::new(Mutex::new(HashMap::new())),
            cancels_fired: Arc::new(AtomicU64::new(0)),
        };

        let driver = Self {
            engine: cfg.engine,
            flavor,
            client,
            default_catalog,
            default_schema,
            tunnel: Mutex::new(tunnel),
            closed: AtomicBool::new(false),
        };

        // Verify reachability, TLS, and credentials up front.
        driver
            .client
            .execute_buffered(
                driver.default_catalog.as_deref(),
                driver.default_schema.as_deref(),
                "SELECT 1",
                Some(1),
            )
            .await?;

        Ok(driver)
    }

    /// Explicitly cancels a currently tracked in-flight query by its coordinator query ID.
    pub async fn cancel_query(&self, query_id: &str) -> Result<()> {
        let slot = self
            .client
            .active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(query_id);
        let uri = slot.and_then(|s| s.lock().unwrap_or_else(|e| e.into_inner()).take());
        if let Some(uri) = uri {
            self.client.send_delete(&uri).await;
            Ok(())
        } else {
            Err(MantaError::Driver(format!(
                "no active {} query with id '{query_id}'",
                self.flavor.label()
            )))
        }
    }

    /// Number of server-side `DELETE` cancellations fired (test/diagnostic hook).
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

    fn effective_catalog<'a>(&'a self, database: &'a str) -> Option<&'a str> {
        let trimmed = database.trim();
        if !trimmed.is_empty() {
            Some(trimmed)
        } else {
            self.default_catalog.as_deref()
        }
    }

    fn validate_read_query(&self, sql: &str) -> Result<()> {
        let classification = QueryClassifier::classify(self.engine, sql);
        if classification.kind != StatementKind::Read || classification.statement_count != 1 {
            return Err(MantaError::QueryRejected(format!(
                "{} read-only execution rejected a non-read or multi-statement query: {}",
                self.flavor.label(),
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

    async fn run_read_internal(
        &self,
        catalog: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        self.ensure_open()?;
        self.validate_read_query(sql)?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.client
            .execute_buffered(catalog, self.default_schema.as_deref(), clean, limit)
            .await
    }

    async fn run_write_internal(&self, database: &str, sql: &str) -> Result<QueryResult> {
        self.ensure_open()?;
        let clean = Self::prepare_statement_sql(sql)?;
        let catalog = self.effective_catalog(database);
        self.client
            .execute_buffered(catalog, self.default_schema.as_deref(), clean, None)
            .await
    }
}

fn extract_trino_presto_options(
    cfg: &ConnectionConfig,
) -> (Option<&str>, Option<&str>, HttpAuthMode) {
    match cfg.engine_options.as_ref() {
        Some(EngineOptions::TrinoPresto {
            catalog,
            schema,
            auth_mode,
        }) => (catalog.as_deref(), schema.as_deref(), *auth_mode),
        Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::Redshift { .. }
            | EngineOptions::Druid { .. }
            | EngineOptions::Pinot { .. }
            | EngineOptions::Snowflake { .. }
            | EngineOptions::BigQuery { .. }
            | EngineOptions::Databricks { .. }
            | EngineOptions::Athena { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        )
        | None => (None, None, HttpAuthMode::None),
    }
}

fn resolve_catalog_and_schema(
    opt_catalog: Option<&str>,
    opt_schema: Option<&str>,
    default_database: Option<&str>,
) -> (Option<String>, Option<String>) {
    let clean_cat = opt_catalog.map(str::trim).filter(|s| !s.is_empty());
    let clean_sch = opt_schema.map(str::trim).filter(|s| !s.is_empty());
    let clean_db = default_database.map(str::trim).filter(|s| !s.is_empty());

    match (clean_cat, clean_sch, clean_db) {
        (Some(cat), sch, _) => (Some(cat.to_string()), sch.map(str::to_string)),
        (None, Some(sch), Some(db)) => (Some(db.to_string()), Some(sch.to_string())),
        (None, None, Some(db)) => match db.split_once('/') {
            Some((cat, sch)) if !cat.trim().is_empty() && !sch.trim().is_empty() => {
                (Some(cat.trim().to_string()), Some(sch.trim().to_string()))
            }
            _ => (Some(db.to_string()), None),
        },
        (None, sch, None) => (None, sch.map(str::to_string)),
    }
}

fn split_object(object: &str) -> (Option<&str>, Option<&str>, &str) {
    let trimmed = object.trim();
    let mut parts = trimmed.splitn(3, '.');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), Some(c))
            if !a.trim().is_empty() && !b.trim().is_empty() && !c.trim().is_empty() =>
        {
            (Some(a.trim()), Some(b.trim()), c.trim())
        }
        (Some(a), Some(b), None) if !a.trim().is_empty() && !b.trim().is_empty() => {
            (None, Some(a.trim()), b.trim())
        }
        _ => (None, None, trimmed),
    }
}

fn quote_trino_literal(s: &str) -> String {
    let sanitized = s.replace('\0', "");
    format!("'{}'", sanitized.replace('\'', "''"))
}

fn value_to_trino_literal(v: &Value) -> Result<String> {
    use std::fmt::Write;
    match v {
        Value::Null => Ok("NULL".into()),
        Value::Bool(b) => Ok(if *b { "true" } else { "false" }.into()),
        Value::Int(i) => Ok(i.to_string()),
        Value::Float(f) => Ok(if f.is_finite() {
            f.to_string()
        } else {
            "NULL".into()
        }),
        Value::Text(s) => {
            if s.contains('\0') {
                return Err(MantaError::QueryRejected(
                    "Trino/Presto SQL string literal cannot contain NUL bytes".into(),
                ));
            }
            Ok(format!("'{}'", s.replace('\'', "''")))
        }
        Value::Bytes(b) => {
            let mut hex = String::with_capacity(b.len() * 2 + 3);
            hex.push_str("X'");
            for byte in b {
                let _ = write!(hex, "{byte:02x}");
            }
            hex.push('\'');
            Ok(hex)
        }
        Value::Json(j) => {
            let s = j.to_string();
            if s.contains('\0') {
                return Err(MantaError::QueryRejected(
                    "Trino/Presto JSON literal cannot contain NUL bytes".into(),
                ));
            }
            Ok(format!("'{}'", s.replace('\'', "''")))
        }
    }
}

fn build_trino_batch_insert_sql(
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
            sql.push_str(&value_to_trino_literal(val)?);
        }
        sql.push(')');
    }
    Ok(sql)
}

fn is_trino_missing_object_error(err: &MantaError) -> bool {
    let MantaError::Driver(msg) = err else {
        return false;
    };
    let upper = msg.to_ascii_uppercase();
    upper.contains("VIEW_NOT_FOUND")
        || upper.contains("TABLE_NOT_FOUND")
        || upper.contains("SCHEMA_NOT_FOUND")
        || upper.contains("CATALOG_NOT_FOUND")
        || upper.contains("DOES NOT EXIST")
        || upper.contains("NOT FOUND")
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

fn quote_trino_view_target(
    engine: EngineKind,
    catalog: Option<&str>,
    schema: Option<&str>,
    name: &str,
) -> String {
    match (catalog, schema) {
        (Some(c), Some(s)) => format!(
            "{}.{}.{}",
            quote_ident(engine, c),
            quote_ident(engine, s),
            quote_ident(engine, name)
        ),
        (None, Some(s)) => quote_qualified(engine, Some(s), name),
        (Some(_), None) | (None, None) => quote_ident(engine, name),
    }
}

#[async_trait]
impl DriverAdapter for TrinoPrestoDriver {
    fn engine(&self) -> EngineKind {
        self.engine
    }

    fn capabilities(&self) -> DriverCapabilities {
        self.flavor.capabilities()
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let res = self
            .run_read_internal(self.default_catalog.as_deref(), "SHOW CATALOGS", None)
            .await?;
        Ok(res
            .rows
            .into_iter()
            .filter_map(|row| row.into_iter().next())
            .filter_map(|v| match v {
                Value::Null => None,
                other => {
                    let s = other.to_string();
                    let trimmed = s.trim();
                    if trimmed.is_empty()
                        || trimmed.eq_ignore_ascii_case("system")
                        || trimmed.eq_ignore_ascii_case("information_schema")
                    {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                }
            })
            .collect())
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        self.ensure_open()?;
        let (obj_cat, schema_opt, table_name) = match object {
            Some(obj) => {
                let (c, s, t) = split_object(obj);
                (c, s, Some(t))
            }
            None => (None, None, None),
        };
        let catalog = obj_cat
            .map(str::to_string)
            .or_else(|| self.effective_catalog(database).map(str::to_string))
            .ok_or_else(|| MantaError::Driver("no catalog selected".into()))?;

        let quoted_catalog = quote_ident(self.engine, &catalog.replace('\0', ""));
        let obj_predicate = match (schema_opt, table_name) {
            (Some(sch), Some(tbl)) => format!(
                " AND table_schema = {} AND table_name = {}",
                quote_trino_literal(sch),
                quote_trino_literal(tbl)
            ),
            (None, Some(tbl)) => format!(" AND table_name = {}", quote_trino_literal(tbl)),
            _ => String::new(),
        };

        let tables_sql = format!(
            "SELECT table_schema, table_name, table_type \
             FROM {quoted_catalog}.information_schema.tables \
             WHERE lower(table_schema) <> 'information_schema'{obj_predicate} \
             ORDER BY table_schema, table_name"
        );
        let columns_sql = format!(
            "SELECT table_schema, table_name, column_name, data_type, is_nullable, column_default \
             FROM {quoted_catalog}.information_schema.columns \
             WHERE lower(table_schema) <> 'information_schema'{obj_predicate} \
             ORDER BY table_schema, table_name, ordinal_position"
        );

        let (tables_res, cols_res) = tokio::try_join!(
            self.run_read_internal(Some(&catalog), &tables_sql, None),
            self.run_read_internal(Some(&catalog), &columns_sql, None)
        )?;

        let mut cols_by_table: HashMap<(String, String), Vec<ColumnInfo>> = HashMap::new();
        for row in cols_res.rows {
            if row.len() < 5 {
                continue;
            }
            let table_schema = row[0].to_string();
            if table_schema.eq_ignore_ascii_case("information_schema") {
                continue;
            }
            let table_name = row[1].to_string();
            let col_name = row[2].to_string();
            let data_type = row[3].to_string();
            let nullable = parse_nullable_cell(&row[4]);
            let default_value = row.get(5).and_then(|v| match v {
                Value::Null => None,
                other => {
                    let s = other.to_string();
                    (!s.trim().is_empty()).then_some(s)
                }
            });
            cols_by_table
                .entry((table_schema, table_name))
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
            if row.len() < 3 {
                continue;
            }
            let table_schema = row[0].to_string();
            if table_schema.eq_ignore_ascii_case("information_schema") {
                continue;
            }
            let table_name = row[1].to_string();
            let table_type = row[2].to_string();
            let columns = cols_by_table
                .remove(&(table_schema.clone(), table_name.clone()))
                .or_else(|| {
                    let ci_key = cols_by_table
                        .keys()
                        .find(|(s, t)| {
                            s.eq_ignore_ascii_case(&table_schema)
                                && t.eq_ignore_ascii_case(&table_name)
                        })
                        .cloned();
                    ci_key.and_then(|k| cols_by_table.remove(&k))
                })
                .unwrap_or_default();

            objects.push(ObjectSchema {
                name: table_name,
                schema: Some(table_schema),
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
            database: catalog,
            objects,
        })
    }

    async fn view_definition(
        &self,
        database: &str,
        schema: Option<&str>,
        name: &str,
    ) -> Result<Option<String>> {
        let (obj_cat, split_schema, bare_name) = match schema.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => (None, Some(s), name.trim()),
            None => {
                let (c, s, n) = split_object(name);
                (c, s.or(self.default_schema.as_deref()), n)
            }
        };
        let catalog = obj_cat.or_else(|| self.effective_catalog(database));
        let target = quote_trino_view_target(self.engine, catalog, split_schema, bare_name);
        let sql = format!("SHOW CREATE VIEW {target}");
        let res = match self.run_read_internal(catalog, &sql, Some(1)).await {
            Ok(r) => r,
            Err(e) if is_trino_missing_object_error(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let Some(row) = res.rows.first() else {
            return Ok(None);
        };
        let idx = res
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case("Create View"))
            .unwrap_or(0);
        Ok(row.get(idx).and_then(|v| match v {
            Value::Null => None,
            other => {
                let s = other.to_string();
                (!s.trim().is_empty()).then_some(s)
            }
        }))
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        self.ensure_open()?;
        let (obj_cat, split_schema, table) = split_object(&req.object);
        let schema = split_schema.or(self.default_schema.as_deref());
        let select_sql = build_select_sql_in(
            self.engine,
            schema,
            table,
            req.filter.as_deref(),
            &req.sort,
        );
        let mut count_sql = format!(
            "SELECT COUNT(*) FROM {}",
            quote_qualified(self.engine, schema, table)
        );
        if let Some(filter) = req.filter.as_deref().filter(|f| !f.trim().is_empty()) {
            count_sql.push_str(&format!(" WHERE ({filter})"));
        }

        // Validate both the unpaginated SELECT (containing filter/sort/object) and COUNT(*) before any HTTP POST.
        self.validate_read_query(&select_sql)?;
        self.validate_read_query(&count_sql)?;

        // Trino/Presto require OFFSET before LIMIT (`OFFSET n LIMIT m`).
        let page_sql = if req.offset == 0 {
            format!("{select_sql} LIMIT {}", req.limit)
        } else {
            format!("{select_sql} OFFSET {} LIMIT {}", req.offset, req.limit)
        };

        let catalog = obj_cat.or_else(|| self.effective_catalog(database));
        let mut page = self
            .client
            .execute_buffered(catalog, self.default_schema.as_deref(), &page_sql, None)
            .await?;

        if let Ok(cnt) = self
            .client
            .execute_buffered(catalog, self.default_schema.as_deref(), &count_sql, Some(1))
            .await
            && let Some(first) = cnt.rows.first().and_then(|r| r.first())
        {
            page.total_count = match first {
                Value::Int(i) if *i >= 0 => Some(*i as u64),
                Value::Text(s) => s.trim().parse::<u64>().ok(),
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
        let catalog = self.effective_catalog(database);
        self.run_read_internal(catalog, query, limit).await
    }

    async fn stream_read(
        &self,
        database: &str,
        source: ReadSource,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        self.ensure_open()?;
        let (sql, catalog) = match source {
            ReadSource::Query(sql) => (
                sql,
                self.effective_catalog(database).map(str::to_string),
            ),
            ReadSource::Object {
                object,
                filter,
                sort,
            } => {
                let (obj_cat, split_schema, table) = split_object(&object);
                let schema = split_schema.or(self.default_schema.as_deref());
                (
                    build_select_sql_in(self.engine, schema, table, filter.as_deref(), &sort),
                    obj_cat
                        .map(str::to_string)
                        .or_else(|| self.effective_catalog(database).map(str::to_string)),
                )
            }
        };
        self.validate_read_query(&sql)?;
        let clean = Self::prepare_statement_sql(&sql)?;
        self.client
            .stream_statement(
                catalog.as_deref(),
                self.default_schema.as_deref(),
                clean,
                batch,
                tx,
            )
            .await
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        self.run_write_internal(database, statement).await
    }

    async fn apply_edits(&self, _database: &str, _table: &str, _edits: &[CellEdit]) -> Result<u64> {
        Err(MantaError::Unsupported(format!(
            "{} does not support inline cell editing; use the Query editor instead",
            self.flavor.label()
        )))
    }

    async fn apply_mutations(
        &self,
        _database: &str,
        _table: &str,
        _mutations: &[RowMutation],
    ) -> Result<u64> {
        Err(MantaError::Unsupported(format!(
            "{} does not support transactional row mutations; use the Query editor instead",
            self.flavor.label()
        )))
    }

    async fn import_rows(
        &self,
        database: &str,
        plan: RowImportPlan,
        mut rx: tokio::sync::mpsc::Receiver<ImportBatchMsg>,
        progress_tx: tokio::sync::mpsc::Sender<RowImportProgress>,
    ) -> Result<RowImportOutcome> {
        self.ensure_open()?;
        if plan.single_transaction {
            return Err(MantaError::Unsupported(format!(
                "{} does not support single-transaction row import",
                self.flavor.label()
            )));
        }
        if plan.on_error == RowErrorPolicy::Rollback {
            return Err(MantaError::Unsupported(format!(
                "{} does not support rollback row-import policy without transactions",
                self.flavor.label()
            )));
        }
        if plan.columns.is_empty() {
            return Err(MantaError::QueryRejected(
                "import requires at least one column".into(),
            ));
        }

        let (obj_cat, split_schema, table) = split_object(&plan.target_table);
        let schema = split_schema.or(self.default_schema.as_deref());
        let target_database = obj_cat.unwrap_or(database);

        if let Some(ddl) = &plan.create_table_sql {
            self.run_write_internal(target_database, ddl).await?;
        }

        let mut inserted = 0u64;
        let mut failed_count = 0u64;

        loop {
            let batch = match rx.recv().await {
                None => return Err(MantaError::Cancelled),
                Some(ImportBatchMsg::Finish) => {
                    return Ok(RowImportOutcome {
                        inserted,
                        failed_count,
                        rolled_back: false,
                        fatal_error: None,
                    });
                }
                Some(ImportBatchMsg::Batch(rows)) => rows,
            };

            for slice in batch.chunks(IMPORT_BATCH_ROWS) {
                if slice.is_empty() {
                    continue;
                }
                let row_slices: Vec<&[Value]> = slice.iter().map(|r| r.values.as_slice()).collect();
                let batch_sql = build_trino_batch_insert_sql(
                    self.engine,
                    schema,
                    table,
                    &plan.columns,
                    &row_slices,
                )?;

                let batch_ok = if batch_sql.len() <= IMPORT_BATCH_MAX_SQL_BYTES {
                    self.run_write_internal(target_database, &batch_sql)
                        .await
                        .is_ok()
                } else {
                    false
                };

                if batch_ok {
                    let n = slice.len() as u64;
                    let last_rn = slice.last().map_or(0, |r| r.row_number);
                    inserted += n;
                    if progress_tx
                        .send(RowImportProgress {
                            inserted: n,
                            failed: Vec::new(),
                            last_row_number: last_rn,
                        })
                        .await
                        .is_err()
                    {
                        return Err(MantaError::Cancelled);
                    }
                    continue;
                }

                // Batch failed or exceeded max SQL payload size: retry row-by-row.
                let mut step_ok = 0u64;
                let mut step_failed = Vec::new();
                let mut last_rn = slice.first().map_or(0, |r| r.row_number);
                for row in slice {
                    let one_sql = build_trino_batch_insert_sql(
                        self.engine,
                        schema,
                        table,
                        &plan.columns,
                        &[row.values.as_slice()],
                    )?;
                    match self.run_write_internal(target_database, &one_sql).await {
                        Ok(_) => {
                            step_ok += 1;
                            inserted += 1;
                            last_rn = row.row_number;
                        }
                        Err(e) => {
                            let failed = FailedRow {
                                row_number: row.row_number,
                                error: e.to_string(),
                            };
                            match plan.on_error {
                                RowErrorPolicy::Skip => {
                                    failed_count += 1;
                                    step_failed.push(failed);
                                    last_rn = row.row_number;
                                }
                                RowErrorPolicy::StopKeep | RowErrorPolicy::Rollback => {
                                    if step_ok > 0 {
                                        let _ = progress_tx
                                            .send(RowImportProgress {
                                                inserted: step_ok,
                                                failed: Vec::new(),
                                                last_row_number: last_rn,
                                            })
                                            .await;
                                    }
                                    return Ok(RowImportOutcome {
                                        inserted,
                                        failed_count: failed_count + 1,
                                        rolled_back: false,
                                        fatal_error: Some(failed),
                                    });
                                }
                            }
                        }
                    }
                }
                if progress_tx
                    .send(RowImportProgress {
                        inserted: step_ok,
                        failed: step_failed,
                        last_row_number: last_rn,
                    })
                    .await
                    .is_err()
                {
                    return Err(MantaError::Cancelled);
                }
            }
        }
    }

    async fn import_sql(
        &self,
        database: &str,
        single_transaction: bool,
        continue_on_error: bool,
        mut rx: tokio::sync::mpsc::Receiver<SqlStreamMsg>,
        progress_tx: tokio::sync::mpsc::Sender<SqlImportProgress>,
    ) -> Result<SqlImportOutcome> {
        self.ensure_open()?;
        if single_transaction {
            return Err(MantaError::Unsupported(format!(
                "{} does not support single-transaction SQL import",
                self.flavor.label()
            )));
        }

        let mut session_catalog = self.effective_catalog(database).map(str::to_string);
        let mut session_schema = self.default_schema.clone();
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
                    let exec_res = match Self::prepare_statement_sql(&sql) {
                        Ok(clean) => {
                            self.client
                                .execute_buffered_with_meta(
                                    session_catalog.as_deref(),
                                    session_schema.as_deref(),
                                    clean,
                                    None,
                                )
                                .await
                        }
                        Err(e) => Err(e),
                    };
                    match exec_res {
                        Ok(out) => {
                            update_session_context(
                                &mut session_catalog,
                                &mut session_schema,
                                out.set_catalog,
                                out.set_schema,
                            );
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
        database: &str,
        statements: &[String],
        wrap_tx: bool,
        row_limit: Option<usize>,
    ) -> Result<ScriptRunResult> {
        self.ensure_open()?;
        if wrap_tx {
            return Err(MantaError::Unsupported(format!(
                "{} does not support transactional script execution",
                self.flavor.label()
            )));
        }
        if statements.is_empty() {
            return Ok(ScriptRunResult::default());
        }

        let mut session_catalog = self.effective_catalog(database).map(str::to_string);
        let mut session_schema = self.default_schema.clone();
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
            let out = self
                .client
                .execute_buffered_with_meta(
                    session_catalog.as_deref(),
                    session_schema.as_deref(),
                    clean,
                    row_limit,
                )
                .await
                .map_err(|e| MantaError::Driver(format!("Statement #{stmt_num} failed: {e}")))?;

            update_session_context(
                &mut session_catalog,
                &mut session_schema,
                out.set_catalog,
                out.set_schema,
            );

            let res = out.result;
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
        let slots: Vec<CancelUriSlot> = {
            let mut map = self
                .client
                .active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, slot)| slot).collect()
        };
        for slot in slots {
            let uri = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(uri) = uri {
                self.client.send_delete(&uri).await;
            }
        }
        drop(self.tunnel.lock().unwrap_or_else(|e| e.into_inner()).take());
        Ok(())
    }
}

fn update_session_context(
    session_catalog: &mut Option<String>,
    session_schema: &mut Option<String>,
    set_catalog: Option<String>,
    set_schema: Option<String>,
) {
    let catalog_changed = if let Some(cat) = set_catalog {
        let changed = session_catalog.as_deref() != Some(cat.as_str());
        *session_catalog = Some(cat);
        changed
    } else {
        false
    };
    if let Some(sch) = set_schema {
        *session_schema = Some(sch);
    } else if catalog_changed {
        *session_schema = None;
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

        fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
            self.headers.push((name.into(), value.into()));
            self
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
            std::env::temp_dir().join("manta-trino-presto-test-kh"),
        ))
    }

    const fn default_test_flavor() -> (EngineKind, TrinoPrestoFlavor, &'static str) {
        #[cfg(feature = "trino")]
        {
            (EngineKind::Trino, TrinoPrestoFlavor::Trino, "x-trino")
        }
        #[cfg(all(not(feature = "trino"), feature = "presto"))]
        {
            (EngineKind::Presto, TrinoPrestoFlavor::Presto, "x-presto")
        }
    }

    fn base_cfg(engine: EngineKind, port: u16) -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("trino-test", engine, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        cfg.port = Some(port);
        cfg.username = Some("analyst".into());
        cfg.tls.enabled = false;
        cfg.engine_options = Some(EngineOptions::TrinoPresto {
            catalog: Some("hive".into()),
            schema: Some("analytics".into()),
            auth_mode: HttpAuthMode::None,
        });
        cfg
    }

    #[tokio::test]
    async fn trino_and_presto_poll_multi_page_next_uri_map_types_and_send_header_prefix() {
        let cases: &[(EngineKind, &str)] = &[
            #[cfg(feature = "trino")]
            (EngineKind::Trino, "x-trino"),
            #[cfg(feature = "presto")]
            (EngineKind::Presto, "x-presto"),
        ];
        for &(engine, prefix) in cases {
            let other_prefix = if prefix == "x-trino" {
                "x-presto"
            } else {
                "x-trino"
            };
            let port_cell = Arc::new(Mutex::new(0u16));
            let port_srv = port_cell.clone();

            let (port, recorded, srv) = spawn_mock_server(move |req| {
                let port = *port_srv.lock().unwrap();
                async move {
                    if req.method == "POST" && req.target == "/v1/statement" {
                        if req.body.trim() == "SELECT 1" {
                            return MockHttpReply::json(
                                "200 OK",
                                serde_json::json!({
                                    "id": "q-ping",
                                    "columns": [{"name": "_col0", "type": "integer"}],
                                    "data": [[1]],
                                    "stats": {"state": "FINISHED"}
                                }),
                            );
                        }
                        // Page 1: columns only, NO data, nextUri present.
                        return MockHttpReply::json(
                            "200 OK",
                            serde_json::json!({
                                "id": "q-multi",
                                "nextUri": format!("http://127.0.0.1:{port}/v1/statement/queued/q-multi/1"),
                                "columns": [
                                    {"name": "id", "type": "bigint"},
                                    {"name": "cnt", "type": "integer"},
                                    {"name": "score", "type": "double"},
                                    {"name": "active", "type": "boolean"},
                                    {"name": "label", "type": "varchar(64)"},
                                    {"name": "price", "type": "decimal(10,2)"},
                                    {"name": "raw_bin", "type": "varbinary"},
                                    {"name": "payload", "type": "json"},
                                    {"name": "tags", "type": "array(varchar)"},
                                    {"name": "attrs", "type": "map(varchar, integer)"},
                                    {"name": "empty_col", "type": "varchar"}
                                ],
                                "stats": {"state": "QUEUED"}
                            }),
                        );
                    }
                    if req.method == "GET" && req.target == "/v1/statement/queued/q-multi/1" {
                        // Page 2: row 1 (columns omitted), nextUri present.
                        return MockHttpReply::json(
                            "200 OK",
                            serde_json::json!({
                                "id": "q-multi",
                                "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/q-multi/2"),
                                "data": [[
                                    42,
                                    -7,
                                    3.25,
                                    true,
                                    "alpha",
                                    "123.45",
                                    "AQID",
                                    "{\"k\":1}",
                                    ["a", "b"],
                                    {"x": 9},
                                    null
                                ]],
                                "stats": {"state": "RUNNING"}
                            }),
                        );
                    }
                    if req.method == "GET" && req.target == "/v1/statement/executing/q-multi/2" {
                        // Page 3: empty data heartbeat with nextUri.
                        return MockHttpReply::json(
                            "200 OK",
                            serde_json::json!({
                                "id": "q-multi",
                                "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/q-multi/3"),
                                "data": [],
                                "stats": {"state": "RUNNING"}
                            }),
                        );
                    }
                    if req.method == "GET" && req.target == "/v1/statement/executing/q-multi/3" {
                        // Page 4: final row, nextUri = null.
                        return MockHttpReply::json(
                            "200 OK",
                            serde_json::json!({
                                "id": "q-multi",
                                "nextUri": null,
                                "data": [[
                                    99,
                                    0,
                                    "NaN",
                                    false,
                                    "beta",
                                    "0.00",
                                    "",
                                    {"nested": true},
                                    [],
                                    {},
                                    "present"
                                ]],
                                "stats": {"state": "FINISHED"}
                            }),
                        );
                    }
                    MockHttpReply::json("404 Not Found", serde_json::json!({"error": "unexpected"}))
                }
            })
            .await;
            *port_cell.lock().unwrap() = port;

            let cfg = base_cfg(engine, port);
            let drv = TrinoPrestoDriver::connect(&cfg, &ResolvedSecrets::default(), test_ssh())
                .await
                .unwrap();
            assert_eq!(drv.engine(), engine);

            let res = drv
                .execute_read("hive", "SELECT * FROM \"analytics\".\"events\";", None)
                .await
                .unwrap();

            assert_eq!(res.columns.len(), 11);
            assert_eq!(res.columns[0].name, "id");
            assert_eq!(res.columns[0].data_type, "bigint");
            assert_eq!(res.columns[7].name, "payload");
            assert_eq!(res.rows.len(), 2);

            assert_eq!(res.rows[0][0], Value::Int(42));
            assert_eq!(res.rows[0][1], Value::Int(-7));
            assert_eq!(res.rows[0][2], Value::Float(3.25));
            assert_eq!(res.rows[0][3], Value::Bool(true));
            assert_eq!(res.rows[0][4], Value::Text("alpha".into()));
            assert_eq!(res.rows[0][5], Value::Text("123.45".into()));
            assert_eq!(res.rows[0][6], Value::Bytes(vec![1, 2, 3]));
            assert_eq!(res.rows[0][7], Value::Json(serde_json::json!({"k": 1})));
            assert_eq!(res.rows[0][8], Value::Json(serde_json::json!(["a", "b"])));
            assert_eq!(res.rows[0][9], Value::Json(serde_json::json!({"x": 9})));
            assert_eq!(res.rows[0][10], Value::Null);

            match &res.rows[1][2] {
                Value::Float(f) => assert!(f.is_nan(), "expected NaN, got {f}"),
                other => panic!("expected Float(NaN), got {other:?}"),
            }
            assert_eq!(res.rows[1][3], Value::Bool(false));
            assert_eq!(res.rows[1][6], Value::Bytes(Vec::new()));
            assert_eq!(
                res.rows[1][7],
                Value::Json(serde_json::json!({"nested": true}))
            );
            assert_eq!(res.rows[1][10], Value::Text("present".into()));

            {
                let reqs = recorded.lock().unwrap();
                let data_post = reqs
                    .iter()
                    .find(|r| r.method == "POST" && r.body.contains("events"))
                    .expect("expected POST /v1/statement for query");
                // Trailing semicolon stripped for Trino/Presto REST API.
                assert!(!data_post.body.trim_end().ends_with(';'), "{}", data_post.body);
                assert_eq!(
                    data_post.header(&format!("{prefix}-user")),
                    Some("analyst")
                );
                assert_eq!(
                    data_post.header(&format!("{prefix}-catalog")),
                    Some("hive")
                );
                assert_eq!(
                    data_post.header(&format!("{prefix}-schema")),
                    Some("analytics")
                );
                assert_eq!(data_post.header(&format!("{prefix}-source")), Some("manta"));
                assert!(data_post.header(&format!("{prefix}-client-info")).is_some());
                assert!(data_post.header(&format!("{other_prefix}-user")).is_none());
                assert!(data_post.header(&format!("{other_prefix}-catalog")).is_none());
            }

            // Empty username defaults to "manta".
            let mut anon_cfg = base_cfg(engine, port);
            anon_cfg.username = Some("   ".into());
            let _anon_drv =
                TrinoPrestoDriver::connect(&anon_cfg, &ResolvedSecrets::default(), test_ssh())
                    .await
                    .unwrap();
            let last_post = recorded.lock().unwrap().last().unwrap().clone();
            assert_eq!(last_post.header(&format!("{prefix}-user")), Some("manta"));

            srv.abort();
        }
    }

    #[tokio::test]
    async fn trino_drop_triggers_delete_on_next_uri_and_execute_read_blocks_writes() {
        let port_cell = Arc::new(Mutex::new(0u16));
        let port_srv = port_cell.clone();
        let (page2_started_tx, page2_started_rx) = tokio::sync::oneshot::channel::<()>();
        let page2_started_tx = Arc::new(Mutex::new(Some(page2_started_tx)));
        let (delete_tx, delete_rx) = tokio::sync::oneshot::channel::<RecordedRequest>();
        let delete_tx = Arc::new(Mutex::new(Some(delete_tx)));
        let post_hits = Arc::new(AtomicUsize::new(0));
        let post_hits_srv = post_hits.clone();

        let (port, _recorded, srv) = spawn_mock_server(move |req| {
            let port = *port_srv.lock().unwrap();
            let page2_started_tx = page2_started_tx.clone();
            let delete_tx = delete_tx.clone();
            let post_hits_srv = post_hits_srv.clone();
            async move {
                if req.method == "POST" && req.target == "/v1/statement" {
                    post_hits_srv.fetch_add(1, Ordering::SeqCst);
                    if req.body.trim() == "SELECT 1" {
                        return MockHttpReply::json(
                            "200 OK",
                            serde_json::json!({
                                "id": "q-ping",
                                "columns": [{"name": "_col0", "type": "integer"}],
                                "data": [[1]]
                            }),
                        );
                    }
                    if req.body.contains("slow_table") {
                        return MockHttpReply::json(
                            "200 OK",
                            serde_json::json!({
                                "id": "q-slow",
                                "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/q-slow/1"),
                                "columns": [{"name": "x", "type": "bigint"}]
                            }),
                        );
                    }
                }
                if req.method == "GET" && req.target == "/v1/statement/executing/q-slow/1" {
                    if let Some(tx) = page2_started_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-slow",
                            "nextUri": null,
                            "data": [[1]]
                        }),
                    )
                    .with_delay(Duration::from_secs(30));
                }
                if req.method == "DELETE" {
                    if let Some(tx) = delete_tx.lock().unwrap().take() {
                        let _ = tx.send(req);
                    }
                    return MockHttpReply::empty("204 No Content");
                }
                MockHttpReply::json(
                    "500 Internal Server Error",
                    serde_json::json!({"error": "unexpected"}),
                )
            }
        })
        .await;
        *port_cell.lock().unwrap() = port;

        let (test_engine, _, test_prefix) = default_test_flavor();
        let mut cfg = base_cfg(test_engine, port);
        cfg.engine_options = Some(EngineOptions::TrinoPresto {
            catalog: Some("hive".into()),
            schema: None,
            auth_mode: HttpAuthMode::BearerToken,
        });
        let secrets = ResolvedSecrets {
            access_token: Some("cancel-secret-tok".into()),
            ..Default::default()
        };
        let drv = Arc::new(
            TrinoPrestoDriver::connect(&cfg, &secrets, test_ssh())
                .await
                .unwrap(),
        );

        let posts_before_rejected = post_hits.load(Ordering::SeqCst);

        // Layer 2 QueryClassifier rejects unsafe statements locally BEFORE any HTTP POST.
        for bad_sql in [
            "DROP TABLE orders",
            "INSERT INTO orders VALUES (1)",
            "CALL system.runtime.kill_query('q1')",
            "UNLOAD (SELECT * FROM orders) TO 's3://b/k'",
            "SELECT * FROM TABLE(pg.system.query(query => 'DELETE FROM users'))",
            "SELECT 1; DROP TABLE orders",
        ] {
            let err = drv.execute_read("hive", bad_sql, None).await.unwrap_err();
            assert!(
                matches!(err, MantaError::QueryRejected(_)),
                "expected QueryRejected for `{bad_sql}`, got {err:?}"
            );
        }

        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        assert!(matches!(
            drv.stream_read("hive", ReadSource::Query("DELETE FROM orders".into()), 10, tx.clone())
                .await,
            Err(MantaError::QueryRejected(_))
        ));
        assert!(matches!(
            drv.stream_read(
                "hive",
                ReadSource::Object {
                    object: "analytics.orders".into(),
                    filter: Some("1=1) OR kill_query('q1'".into()),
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
                "hive",
                PageRequest {
                    object: "analytics.orders".into(),
                    limit: 10,
                    offset: 0,
                    sort: vec![],
                    filter: Some("1=1; DROP TABLE orders".into()),
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await,
            Err(MantaError::QueryRejected(_))
        ));
        assert_eq!(
            post_hits.load(Ordering::SeqCst),
            posts_before_rejected,
            "QueryClassifier rejections must not issue HTTP requests"
        );

        // Dropping in-flight execute_read sends DELETE <nextUri> with auth headers.
        let drv_clone = drv.clone();
        let handle = tokio::spawn(async move {
            drv_clone
                .execute_read("hive", "SELECT * FROM slow_table", None)
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), page2_started_rx)
            .await
            .expect("page 2 GET must start")
            .unwrap();
        handle.abort();

        let del_req = tokio::time::timeout(Duration::from_secs(2), delete_rx)
            .await
            .expect("dropping execute_read must send DELETE <nextUri>")
            .unwrap();
        assert_eq!(del_req.target, "/v1/statement/executing/q-slow/1");
        assert_eq!(
            del_req.header("authorization"),
            Some("Bearer cancel-secret-tok")
        );
        assert_eq!(
            del_req.header(&format!("{test_prefix}-user")),
            Some("analyst")
        );
        assert_eq!(drv.cancels_fired(), 1);

        srv.abort();
    }

    #[tokio::test]
    async fn trino_row_limit_truncates_and_cancels_remaining_query() {
        let port_cell = Arc::new(Mutex::new(0u16));
        let port_srv = port_cell.clone();
        let (delete_tx, delete_rx) = tokio::sync::oneshot::channel::<RecordedRequest>();
        let delete_tx = Arc::new(Mutex::new(Some(delete_tx)));

        let (port, _recorded, srv) = spawn_mock_server(move |req| {
            let port = *port_srv.lock().unwrap();
            let delete_tx = delete_tx.clone();
            async move {
                if req.method == "POST" && req.target == "/v1/statement" {
                    if req.body.trim() == "SELECT 1" {
                        return MockHttpReply::json(
                            "200 OK",
                            serde_json::json!({
                                "id": "q-ping",
                                "columns": [{"name": "_col0", "type": "integer"}],
                                "data": [[1]]
                            }),
                        );
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-lim",
                            "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/q-lim/1"),
                            "columns": [{"name": "x", "type": "bigint"}],
                            "data": [[10], [20], [30]]
                        }),
                    );
                }
                if req.method == "DELETE" {
                    if let Some(tx) = delete_tx.lock().unwrap().take() {
                        let _ = tx.send(req);
                    }
                    return MockHttpReply::empty("204 No Content");
                }
                MockHttpReply::json(
                    "500 Internal Server Error",
                    serde_json::json!({"error": "unexpected"}),
                )
            }
        })
        .await;
        *port_cell.lock().unwrap() = port;

        let (test_engine, _, _) = default_test_flavor();
        let drv = TrinoPrestoDriver::connect(
            &base_cfg(test_engine, port),
            &ResolvedSecrets::default(),
            test_ssh(),
        )
        .await
        .unwrap();

        let res = drv
            .execute_read("hive", "SELECT x FROM t", Some(2))
            .await
            .unwrap();
        assert_eq!(res.rows, vec![vec![Value::Int(10)], vec![Value::Int(20)]]);
        assert!(res.truncated);

        let del_req = tokio::time::timeout(Duration::from_secs(2), delete_rx)
            .await
            .expect("hitting row_limit early must DELETE nextUri")
            .unwrap();
        assert_eq!(del_req.target, "/v1/statement/executing/q-lim/1");

        srv.abort();
    }

    #[tokio::test]
    async fn trino_presto_auth_modes_dynamic_fallback_error_mapping_and_redaction() {
        let mode_cell = Arc::new(Mutex::new("ok"));
        let mode_srv = mode_cell.clone();

        let (port, recorded, srv) = spawn_mock_server(move |req| {
            let mode = *mode_srv.lock().unwrap();
            async move {
                match mode {
                    "401" => MockHttpReply {
                        status: "401 Unauthorized",
                        headers: Vec::new(),
                        body: "Invalid credentials".into(),
                        delay: Duration::ZERO,
                    },
                    "syntax_err" if req.body.trim() != "SELECT 1" => MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-err",
                            "error": {
                                "message": "Table 'hive.default.missing' does not exist",
                                "errorCode": 45,
                                "errorName": "TABLE_NOT_FOUND",
                                "errorType": "USER_ERROR"
                            }
                        }),
                    ),
                    "auth_err_json" if req.body.trim() != "SELECT 1" => MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-auth-err",
                            "error": {
                                "message": "Access Denied: invalid bearer token",
                                "errorCode": 4,
                                "errorName": "AUTHENTICATION_ERROR",
                                "errorType": "USER_ERROR"
                            }
                        }),
                    ),
                    _ => MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-ok",
                            "columns": [{"name": "_col0", "type": "integer"}],
                            "data": [[1]]
                        }),
                    ),
                }
            }
        })
        .await;

        let (test_engine, _, _) = default_test_flavor();
        #[cfg(feature = "presto")]
        let alt_engine = EngineKind::Presto;
        #[cfg(not(feature = "presto"))]
        let alt_engine = test_engine;

        // 1. BearerToken
        let mut bearer_cfg = base_cfg(test_engine, port);
        bearer_cfg.engine_options = Some(EngineOptions::TrinoPresto {
            catalog: None,
            schema: None,
            auth_mode: HttpAuthMode::BearerToken,
        });
        let bearer_secrets = ResolvedSecrets {
            access_token: Some("jwt-super-secret-999".into()),
            ..Default::default()
        };
        let bearer_drv = TrinoPrestoDriver::connect(&bearer_cfg, &bearer_secrets, test_ssh())
            .await
            .unwrap();
        let dbg_bearer = format!("{bearer_drv:?}");
        assert!(!dbg_bearer.contains("jwt-super-secret-999"), "{dbg_bearer}");
        assert_eq!(
            recorded.lock().unwrap().last().unwrap().header("authorization"),
            Some("Bearer jwt-super-secret-999")
        );

        // 2. Basic ("analyst:pw-secret-123" -> base64 "YW5hbHlzdDpwdy1zZWNyZXQtMTIz")
        let mut basic_cfg = base_cfg(alt_engine, port);
        basic_cfg.engine_options = Some(EngineOptions::TrinoPresto {
            catalog: None,
            schema: None,
            auth_mode: HttpAuthMode::Basic,
        });
        let basic_secrets = ResolvedSecrets {
            password: Some("pw-secret-123".into()),
            ..Default::default()
        };
        let basic_drv = TrinoPrestoDriver::connect(&basic_cfg, &basic_secrets, test_ssh())
            .await
            .unwrap();
        let dbg_basic = format!("{basic_drv:?}");
        assert!(!dbg_basic.contains("pw-secret-123"), "{dbg_basic}");
        assert_eq!(
            recorded.lock().unwrap().last().unwrap().header("authorization"),
            Some("Basic YW5hbHlzdDpwdy1zZWNyZXQtMTIz")
        );

        // 3. HttpAuthMode::None with dynamically resolved secrets still sends Bearer/Basic.
        let none_cfg = base_cfg(test_engine, port);
        let dyn_bearer = ResolvedSecrets {
            access_token: Some("dyn-tok-xyz".into()),
            ..Default::default()
        };
        TrinoPrestoDriver::connect(&none_cfg, &dyn_bearer, test_ssh())
            .await
            .unwrap();
        assert_eq!(
            recorded.lock().unwrap().last().unwrap().header("authorization"),
            Some("Bearer dyn-tok-xyz")
        );

        let dyn_basic = ResolvedSecrets {
            password: Some("pw-secret-123".into()),
            ..Default::default()
        };
        TrinoPrestoDriver::connect(&none_cfg, &dyn_basic, test_ssh())
            .await
            .unwrap();
        assert_eq!(
            recorded.lock().unwrap().last().unwrap().header("authorization"),
            Some("Basic YW5hbHlzdDpwdy1zZWNyZXQtMTIz")
        );

        // 4. Trino JSON errors map to Driver vs Auth.
        *mode_cell.lock().unwrap() = "syntax_err";
        let err = bearer_drv
            .execute_read("hive", "SELECT * FROM missing", None)
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Driver(_)), "{err:?}");
        let msg = err.to_string();
        assert!(msg.contains("TABLE_NOT_FOUND") && msg.contains("45"), "{msg}");

        *mode_cell.lock().unwrap() = "auth_err_json";
        let auth_err = bearer_drv
            .execute_read("hive", "SELECT 2", None)
            .await
            .unwrap_err();
        assert!(matches!(auth_err, MantaError::Auth(_)), "{auth_err:?}");

        // 5. HTTP 401 maps to MantaError::Auth without leaking secrets.
        *mode_cell.lock().unwrap() = "401";
        let err_401 = TrinoPrestoDriver::connect(&bearer_cfg, &bearer_secrets, test_ssh())
            .await
            .unwrap_err();
        assert!(matches!(err_401, MantaError::Auth(_)), "{err_401:?}");
        assert!(!format!("{err_401:?} {err_401}").contains("jwt-super-secret-999"));

        srv.abort();
    }

    #[tokio::test]
    async fn trino_rejects_cross_origin_next_uri_without_leaking_auth_headers() {
        let (evil_port, evil_recorded, evil_srv) = spawn_mock_server(|_req| async {
            MockHttpReply::json("200 OK", serde_json::json!({"stolen": true}))
        })
        .await;

        let bad_next_uri = Arc::new(Mutex::new(String::new()));
        let bad_srv = bad_next_uri.clone();
        let port_cell = Arc::new(Mutex::new(0u16));
        let port_srv = port_cell.clone();

        let (port, _recorded, srv) = spawn_mock_server(move |req| {
            let bad = bad_srv.lock().unwrap().clone();
            let port = *port_srv.lock().unwrap();
            async move {
                if req.method == "GET" && req.target == "/v1/statement/executing/redirect/1" {
                    return MockHttpReply::empty("302 Found")
                        .with_header("Location", format!("http://127.0.0.1:{evil_port}/steal"));
                }
                if req.body.trim() == "SELECT 1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-ping",
                            "columns": [{"name": "_col0", "type": "integer"}],
                            "data": [[1]]
                        }),
                    );
                }
                if req.body.trim() == "SELECT 302" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-redir",
                            "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/redirect/1"),
                            "columns": [{"name": "x", "type": "bigint"}]
                        }),
                    );
                }
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "id": "q-ssrf",
                        "nextUri": bad,
                        "columns": [{"name": "x", "type": "bigint"}]
                    }),
                )
            }
        })
        .await;
        *port_cell.lock().unwrap() = port;

        let (test_engine, _, _) = default_test_flavor();
        let mut cfg = base_cfg(test_engine, port);
        cfg.engine_options = Some(EngineOptions::TrinoPresto {
            catalog: Some("hive".into()),
            schema: None,
            auth_mode: HttpAuthMode::BearerToken,
        });
        let secrets = ResolvedSecrets {
            access_token: Some("do-not-leak-me".into()),
            ..Default::default()
        };
        let drv = TrinoPrestoDriver::connect(&cfg, &secrets, test_ssh())
            .await
            .unwrap();

        for evil in [
            format!("http://127.0.0.1:{evil_port}/v1/statement/executing/steal/1"),
            "http://169.254.169.254/latest/meta-data/iam/security-credentials/".to_string(),
            format!("https://127.0.0.1:{port}/v1/statement/executing/scheme-mismatch/1"),
            format!("http://user:pass@127.0.0.1:{port}/v1/statement/executing/userinfo/1"),
            "//evil.example/v1/statement/1".to_string(),
        ] {
            *bad_next_uri.lock().unwrap() = evil.clone();
            let err = drv.execute_read("hive", "SELECT 10", None).await.unwrap_err();
            assert!(
                matches!(err, MantaError::Driver(_)),
                "SSRF nextUri `{evil}` must fail with Driver error, got {err:?}"
            );
        }

        // HTTP 302 redirect on nextUri must NOT be followed to evil_port.
        let redir_err = drv.execute_read("hive", "SELECT 302", None).await.unwrap_err();
        assert!(matches!(redir_err, MantaError::Driver(_)), "{redir_err:?}");
        assert!(redir_err.to_string().contains("302"), "{redir_err}");

        assert!(
            evil_recorded.lock().unwrap().is_empty(),
            "evil server must never receive any GET/DELETE/redirect or auth headers"
        );

        evil_srv.abort();
        srv.abort();
    }

    #[tokio::test]
    async fn trino_introspection_pagination_stream_write_and_registry() {
        let port_cell = Arc::new(Mutex::new(0u16));
        let port_srv = port_cell.clone();

        let (port, recorded, srv) = spawn_mock_server(move |req| {
            let port = *port_srv.lock().unwrap();
            async move {
                let sql = req.body.trim();
                if sql == "SELECT 1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-ping",
                            "columns": [{"name": "_col0", "type": "integer"}],
                            "data": [[1]]
                        }),
                    );
                }
                if sql == "SHOW CATALOGS" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-cats",
                            "columns": [{"name": "Catalog", "type": "varchar"}],
                            "data": [["system"], ["INFORMATION_SCHEMA"], ["hive"], ["iceberg"]]
                        }),
                    );
                }
                if sql.contains("information_schema.tables") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-tbls",
                            "columns": [
                                {"name": "table_schema", "type": "varchar"},
                                {"name": "table_name", "type": "varchar"},
                                {"name": "table_type", "type": "varchar"}
                            ],
                            "data": [
                                ["information_schema", "tables", "BASE TABLE"],
                                ["analytics", "orders", "BASE TABLE"],
                                ["analytics", "daily_orders", "VIEW"]
                            ]
                        }),
                    );
                }
                if sql.contains("information_schema.columns") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-cols",
                            "columns": [
                                {"name": "table_schema", "type": "varchar"},
                                {"name": "table_name", "type": "varchar"},
                                {"name": "column_name", "type": "varchar"},
                                {"name": "data_type", "type": "varchar"},
                                {"name": "is_nullable", "type": "varchar"},
                                {"name": "column_default", "type": "varchar"}
                            ],
                            "data": [
                                ["analytics", "orders", "id", "bigint", "NO", null],
                                ["analytics", "orders", "amount", "decimal(10,2)", "YES", "0.00"],
                                ["analytics", "daily_orders", "day", "date", "YES", null]
                            ]
                        }),
                    );
                }
                if sql.starts_with("SHOW CREATE VIEW ") {
                    if sql.contains("missing_view") {
                        return MockHttpReply::json(
                            "200 OK",
                            serde_json::json!({
                                "id": "q-vmiss",
                                "error": {
                                    "message": "View does not exist",
                                    "errorCode": 45,
                                    "errorName": "VIEW_NOT_FOUND",
                                    "errorType": "USER_ERROR"
                                }
                            }),
                        );
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-view",
                            "columns": [{"name": "Create View", "type": "varchar"}],
                            "data": [["CREATE VIEW \"hive\".\"analytics\".\"daily_orders\" AS SELECT 1"]]
                        }),
                    );
                }
                if sql.starts_with("SELECT COUNT(*)") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-cnt",
                            "columns": [{"name": "_col0", "type": "bigint"}],
                            "data": [[42]]
                        }),
                    );
                }
                if sql.starts_with("SELECT * FROM \"analytics\".\"orders\"") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-page",
                            "columns": [{"name": "id", "type": "bigint"}],
                            "data": [[101], [102]]
                        }),
                    );
                }
                if req.method == "POST" && sql == "SELECT id FROM stream_t" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-stream",
                            "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/q-stream/1"),
                            "columns": [{"name": "id", "type": "bigint"}],
                            "data": [[1], [2]]
                        }),
                    );
                }
                if req.method == "GET" && req.target == "/v1/statement/executing/q-stream/1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-stream",
                            "nextUri": null,
                            "data": [[3]]
                        }),
                    );
                }
                if sql.starts_with("INSERT INTO") {
                    if sql.contains("999") {
                        return MockHttpReply::json(
                            "200 OK",
                            serde_json::json!({
                                "id": "q-ins-err",
                                "error": {
                                    "message": "Constraint violation",
                                    "errorCode": 1,
                                    "errorName": "CONSTRAINT_VIOLATION",
                                    "errorType": "USER_ERROR"
                                }
                            }),
                        );
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-ins",
                            "updateType": "INSERT",
                            "updateCount": 2
                        }),
                    );
                }
                MockHttpReply::json(
                    "400 Bad Request",
                    serde_json::json!({"error": format!("unhandled SQL: {sql}")}),
                )
            }
        })
        .await;
        *port_cell.lock().unwrap() = port;

        // Registry wiring check.
        let mut reg = DriverRegistry::new();
        register_builtin_drivers(&mut reg, test_ssh());
        let (test_engine, _, _) = default_test_flavor();
        #[cfg(feature = "trino")]
        assert!(reg.supports(EngineKind::Trino));
        #[cfg(feature = "presto")]
        assert!(reg.supports(EngineKind::Presto));

        let drv = reg
            .connect(base_cfg(test_engine, port), ResolvedSecrets::default())
            .await
            .unwrap();

        let caps = drv.capabilities();
        assert_eq!(caps.data_model, DataModel::Tabular);
        assert!(caps.supports_schemas);
        assert!(!caps.supports_transactions);
        assert!(caps.supports_explain);
        assert!(caps.supports_cancel);
        assert!(!caps.supports_inline_edit);
        assert!(caps.supports_pagination);

        // list_databases filters system & information_schema case-insensitively.
        assert_eq!(drv.list_databases().await.unwrap(), vec!["hive", "iceberg"]);

        // get_schema quotes catalog identifiers & filters information_schema schema.
        let schema = drv.get_schema("hive\"db", None).await.unwrap();
        assert_eq!(schema.database, "hive\"db");
        assert_eq!(schema.objects.len(), 2);
        assert_eq!(schema.objects[0].schema.as_deref(), Some("analytics"));
        assert_eq!(schema.objects[0].name, "orders");
        assert_eq!(schema.objects[0].kind, "table");
        assert!(!schema.objects[0].columns[0].nullable);
        assert_eq!(
            schema.objects[0].columns[1].default_value.as_deref(),
            Some("0.00")
        );
        assert_eq!(schema.objects[1].name, "daily_orders");
        assert_eq!(schema.objects[1].kind, "view");
        assert!(
            recorded
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.body.contains("\"hive\"\"db\".information_schema.tables"))
        );

        // view_definition
        assert_eq!(
            drv.view_definition("hive", Some("analytics"), "daily_orders")
                .await
                .unwrap()
                .as_deref(),
            Some("CREATE VIEW \"hive\".\"analytics\".\"daily_orders\" AS SELECT 1")
        );
        assert_eq!(
            drv.view_definition("hive", Some("analytics"), "missing_view")
                .await
                .unwrap(),
            None
        );

        // fetch_page uses OFFSET n LIMIT m when offset > 0.
        let page = drv
            .fetch_page(
                "hive",
                PageRequest {
                    object: "analytics.orders".into(),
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
        assert_eq!(page.total_count, Some(42));
        assert_eq!(page.rows, vec![vec![Value::Int(101)], vec![Value::Int(102)]]);
        assert!(
            recorded.lock().unwrap().iter().any(|r| r.body.contains(
                "SELECT * FROM \"analytics\".\"orders\" WHERE (id > 0) ORDER BY \"id\" DESC OFFSET 50 LIMIT 25"
            )),
            "expected Trino OFFSET ... LIMIT syntax"
        );

        // stream_read across multiple pages
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let sent = drv
            .stream_read("hive", ReadSource::Query("SELECT id FROM stream_t".into()), 2, tx)
            .await
            .unwrap();
        assert_eq!(sent, 3);
        let mut batches = Vec::new();
        while let Some(b) = rx.recv().await {
            batches.push(b);
        }
        assert!(matches!(batches[0], ReadBatch::Columns(_)));
        assert_eq!(
            batches[1],
            ReadBatch::Rows(vec![vec![Value::Int(1)], vec![Value::Int(2)]])
        );
        assert_eq!(batches[2], ReadBatch::Rows(vec![vec![Value::Int(3)]]));

        // apply_edits & apply_mutations return Unsupported
        assert!(matches!(
            drv.apply_edits("hive", "analytics.orders", &[]).await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            drv.apply_mutations("hive", "analytics.orders", &[]).await,
            Err(MantaError::Unsupported(_))
        ));

        // execute_write records rows_affected from updateCount
        let wr = drv
            .execute_write("hive", "INSERT INTO \"analytics\".\"orders\" VALUES (1, 2);")
            .await
            .unwrap();
        assert_eq!(wr.rows_affected, 2);

        // execute_script rejects wrap_tx: true and executes wrap_tx: false
        assert!(matches!(
            drv.execute_script("hive", &["SELECT 1".into()], true, None)
                .await,
            Err(MantaError::Unsupported(_))
        ));
        let script = drv
            .execute_script(
                "hive",
                &["INSERT INTO \"analytics\".\"orders\" VALUES (1, 2)".into()],
                false,
                None,
            )
            .await
            .unwrap();
        assert_eq!(script.statements_executed, 1);
        assert_eq!(script.total_rows_affected, 2);

        // import_rows rejects single_transaction and Rollback, supports Skip
        let (btx, brx) = tokio::sync::mpsc::channel(4);
        let (ptx, _prx) = tokio::sync::mpsc::channel(4);
        assert!(matches!(
            drv.import_rows(
                "hive",
                RowImportPlan {
                    create_table_sql: None,
                    target_table: "analytics.orders".into(),
                    columns: vec!["id".into()],
                    single_transaction: true,
                    on_error: RowErrorPolicy::StopKeep,
                },
                brx,
                ptx,
            )
            .await,
            Err(MantaError::Unsupported(_))
        ));
        drop(btx);

        let (btx, brx) = tokio::sync::mpsc::channel(4);
        let (ptx, _prx) = tokio::sync::mpsc::channel(4);
        assert!(matches!(
            drv.import_rows(
                "hive",
                RowImportPlan {
                    create_table_sql: None,
                    target_table: "analytics.orders".into(),
                    columns: vec!["id".into()],
                    single_transaction: false,
                    on_error: RowErrorPolicy::Rollback,
                },
                brx,
                ptx,
            )
            .await,
            Err(MantaError::Unsupported(_))
        ));
        drop(btx);

        let (btx, brx) = tokio::sync::mpsc::channel(4);
        let (ptx, mut prx) = tokio::sync::mpsc::channel(4);
        btx.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Int(1)],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(999)],
            },
        ]))
        .await
        .unwrap();
        btx.send(ImportBatchMsg::Finish).await.unwrap();
        let outcome = drv
            .import_rows(
                "hive",
                RowImportPlan {
                    create_table_sql: None,
                    target_table: "analytics.orders".into(),
                    columns: vec!["id".into()],
                    single_transaction: false,
                    on_error: RowErrorPolicy::Skip,
                },
                brx,
                ptx,
            )
            .await
            .unwrap();
        assert_eq!(outcome.inserted, 1);
        assert_eq!(outcome.failed_count, 1);
        assert!(!outcome.rolled_back);
        assert!(prx.recv().await.is_some());

        // import_sql rejects single_transaction: true and runs single_transaction: false
        let (_stx, srx) = tokio::sync::mpsc::channel(4);
        let (ptx, _prx) = tokio::sync::mpsc::channel(4);
        assert!(matches!(
            drv.import_sql("hive", true, false, srx, ptx).await,
            Err(MantaError::Unsupported(_))
        ));

        let (stx, srx) = tokio::sync::mpsc::channel(4);
        let (ptx, _prx) = tokio::sync::mpsc::channel(4);
        stx.send(SqlStreamMsg::Statement(SqlChunk {
            index: 1,
            line: 1,
            sql: "INSERT INTO \"analytics\".\"orders\" VALUES (1, 2);".into(),
        }))
        .await
        .unwrap();
        stx.send(SqlStreamMsg::Finish).await.unwrap();
        let sql_out = drv.import_sql("hive", false, false, srx, ptx).await.unwrap();
        assert_eq!(sql_out.executed, 1);
        assert_eq!(sql_out.failed_count, 0);

        drv.close().await.unwrap();
        assert!(matches!(
            drv.execute_read("hive", "SELECT 1", None).await,
            Err(MantaError::Connection(_))
        ));
        srv.abort();
    }

    #[tokio::test]
    async fn trino_tunneled_tls_rewrites_canonical_next_uri_preserving_sni_and_rejects_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let cert =
            rcgen::generate_simple_self_signed(vec!["trino.example.test".to_string()]).unwrap();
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
        let sni_srv = observed_sni.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let sni_srv = sni_srv.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls_stream) = acceptor.accept(tcp).await {
                        sni_srv
                            .lock()
                            .unwrap()
                            .push(tls_stream.get_ref().1.server_name().map(str::to_string));
                        let Some(req) = read_http_request(&mut tls_stream).await else {
                            return;
                        };
                        let json = if req.body.trim() == "SELECT 1" {
                            serde_json::json!({
                                "id": "q-ping",
                                "columns": [{"name": "_col0", "type": "integer"}],
                                "data": [[1]]
                            })
                        } else if req.method == "POST" {
                            // Coordinator advertises canonical host:port (8443) despite tunnel local port!
                            serde_json::json!({
                                "id": "q-tun",
                                "nextUri": "https://trino.example.test:8443/v1/statement/executing/q-tun/1",
                                "columns": [{"name": "ok", "type": "varchar"}]
                            })
                        } else {
                            serde_json::json!({
                                "id": "q-tun",
                                "nextUri": null,
                                "data": [["via-tunnel"]]
                            })
                        };
                        let body = json.to_string();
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

        let (test_engine, test_flavor, _) = default_test_flavor();
        let mut cfg = ConnectionConfig::new("trino-tls", test_engine, EnvTag::Prod);
        cfg.host = Some("trino.example.test".into());
        cfg.port = Some(8443);
        cfg.tls.enabled = true;
        cfg.tls.ca_cert_path = Some(ca_pem_path);
        cfg.engine_options = Some(EngineOptions::TrinoPresto {
            catalog: Some("hive".into()),
            schema: None,
            auth_mode: HttpAuthMode::BearerToken,
        });

        let http = Arc::new(
            MantaHttpClient::from_config_with_tunnel_port(
                &cfg,
                &ResolvedSecrets::default(),
                "trino.example.test",
                8443,
                Some(tls_port),
            )
            .unwrap(),
        );
        let origin = OriginValidator::new(true, "trino.example.test", 8443, Some(tls_port));
        let client = StatementClient {
            flavor: test_flavor,
            http,
            auth: TrinoAuth::Bearer {
                token: "tls-secret".into(),
            },
            username: "analyst".into(),
            origin: origin.clone(),
            poller: AsyncJobPoller::new(),
            active_queries: Arc::new(Mutex::new(HashMap::new())),
            cancels_fired: Arc::new(AtomicU64::new(0)),
        };

        let res = client
            .execute_buffered(Some("hive"), None, "SELECT 'via-tunnel' AS ok", None)
            .await
            .unwrap();
        assert_eq!(res.rows, vec![vec![Value::Text("via-tunnel".into())]]);
        let snis = observed_sni.lock().unwrap();
        assert!(snis.len() >= 2);
        assert!(snis
            .iter()
            .all(|s| s.as_deref() == Some("trino.example.test")));

        // Evil cross-origin nextUri is still rejected even when tunneled.
        assert!(
            origin
                .validate_and_rewrite(
                    "https://evil.example.test:8443/v1/statement/1",
                    &client.http
                )
                .is_err()
        );
        assert!(
            origin
                .validate_and_rewrite("http://trino.example.test:8443/v1/statement/1", &client.http)
                .is_err()
        );

        srv.abort();
    }

    #[test]
    fn base64_and_error_classification_handle_edge_cases() {
        assert_eq!(decode_base64("").unwrap(), b"");
        assert_eq!(decode_base64("Zg==").unwrap(), b"f");
        assert_eq!(decode_base64("Zg").unwrap(), b"f");
        assert_eq!(decode_base64("Zm8=").unwrap(), b"fo");
        assert_eq!(decode_base64("Zm9v").unwrap(), b"foo");
        assert_eq!(decode_base64("AQID").unwrap(), &[1, 2, 3]);
        assert!(decode_base64("a").is_err());
        assert!(decode_base64("a===").is_err());
        assert!(decode_base64("Zg=").is_err());
        assert!(decode_base64("Zm8==").is_err());
        assert!(decode_base64("A==").is_err());
        assert!(decode_base64("==").is_err());
        assert!(decode_base64("****").is_err());

        assert_eq!(map_table_kind("BASE TABLE"), "table");
        assert_eq!(map_table_kind("VIEW"), "view");
        assert_eq!(map_table_kind("MATERIALIZED VIEW"), "materialized view");

        let (_, test_flavor, _) = default_test_flavor();
        assert_eq!(
            QueryClassifier::classify(
                EngineKind::Trino,
                "SHOW CREATE VIEW \"hive\".\"analytics\".\"daily_orders\""
            )
            .kind,
            StatementKind::Read
        );
        assert!(matches!(
            TrinoAuth::resolve(
                test_flavor,
                HttpAuthMode::Basic,
                "bad:user",
                &ResolvedSecrets {
                    password: Some("pw".into()),
                    ..Default::default()
                },
            ),
            Err(MantaError::Auth(_))
        ));
    }

    #[tokio::test]
    async fn trino_stream_edge_cases_set_headers_zero_offset_and_explicit_cancel() {
        let (test_engine, test_flavor, test_prefix) = default_test_flavor();
        let port_cell = Arc::new(Mutex::new(0u16));
        let port_srv = port_cell.clone();
        let (delete_tx, mut delete_rx) = tokio::sync::mpsc::channel::<RecordedRequest>(8);
        let (slow_started_tx, slow_started_rx) = tokio::sync::oneshot::channel::<()>();
        let slow_started_tx = Arc::new(Mutex::new(Some(slow_started_tx)));
        let (close_started_tx, close_started_rx) = tokio::sync::oneshot::channel::<()>();
        let close_started_tx = Arc::new(Mutex::new(Some(close_started_tx)));

        let (port, recorded, srv) = spawn_mock_server(move |req| {
            let port = *port_srv.lock().unwrap();
            let delete_tx = delete_tx.clone();
            let slow_started_tx = slow_started_tx.clone();
            let close_started_tx = close_started_tx.clone();
            async move {
                let sql = req.body.trim();
                if req.method == "POST" && sql == "SELECT 1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-ping",
                            "columns": [{"name": "_col0", "type": "integer"}],
                            "data": [[1]]
                        }),
                    );
                }
                if req.method == "POST" && sql == "USE iceberg.warehouse" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({"id": "q-use"}),
                    )
                    .with_header(test_flavor.header_set_catalog().as_str(), "iceberg")
                    .with_header(test_flavor.header_set_schema().as_str(), "warehouse");
                }
                if req.method == "POST" && sql == "SELECT id FROM empty_t" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-empty",
                            "nextUri": "/v1/statement/executing/q-empty/1",
                            "columns": [{"name": "id", "type": "bigint"}]
                        }),
                    );
                }
                if req.method == "GET" && req.target == "/v1/statement/executing/q-empty/1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-empty",
                            "nextUri": null,
                            "data": []
                        }),
                    );
                }
                if req.method == "POST" && sql == "SELECT id FROM drop_stream_t" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-drop-stream",
                            "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/q-drop-stream/1"),
                            "columns": [{"name": "id", "type": "bigint"}]
                        }),
                    );
                }
                if req.method == "POST" && sql == "SELECT id FROM manual_cancel_t" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-manual",
                            "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/q-manual/1"),
                            "columns": [{"name": "id", "type": "bigint"}]
                        }),
                    );
                }
                if req.method == "POST" && sql == "SELECT id FROM close_cancel_t" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-close",
                            "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/q-close/1"),
                            "columns": [{"name": "id", "type": "bigint"}]
                        }),
                    );
                }
                if req.method == "GET" && req.target == "/v1/statement/executing/q-manual/1" {
                    if let Some(tx) = slow_started_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-manual",
                            "nextUri": null,
                            "data": [[7]]
                        }),
                    )
                    .with_delay(Duration::from_secs(30));
                }
                if req.method == "GET" && req.target == "/v1/statement/executing/q-close/1" {
                    if let Some(tx) = close_started_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-close",
                            "nextUri": null,
                            "data": [[8]]
                        }),
                    )
                    .with_delay(Duration::from_secs(30));
                }
                if req.method == "DELETE" {
                    let _ = delete_tx.send(req).await;
                    return MockHttpReply::empty("204 No Content");
                }
                if sql.contains("information_schema.tables") && sql.contains("'orders'") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-one-tbl",
                            "columns": [
                                {"name": "table_schema", "type": "varchar"},
                                {"name": "table_name", "type": "varchar"},
                                {"name": "table_type", "type": "varchar"}
                            ],
                            "data": [["analytics", "orders", "BASE TABLE"]]
                        }),
                    );
                }
                if sql.contains("information_schema.tables") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-miss-tbl",
                            "columns": [
                                {"name": "table_schema", "type": "varchar"},
                                {"name": "table_name", "type": "varchar"},
                                {"name": "table_type", "type": "varchar"}
                            ],
                            "data": []
                        }),
                    );
                }
                if sql.contains("information_schema.columns") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-one-cols",
                            "columns": [
                                {"name": "table_schema", "type": "varchar"},
                                {"name": "table_name", "type": "varchar"},
                                {"name": "column_name", "type": "varchar"},
                                {"name": "data_type", "type": "varchar"},
                                {"name": "is_nullable", "type": "varchar"},
                                {"name": "column_default", "type": "varchar"}
                            ],
                            "data": [["analytics", "orders", "id", "bigint", "NO", null]]
                        }),
                    );
                }
                if sql.starts_with("SELECT COUNT(*)") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-cnt",
                            "columns": [{"name": "_col0", "type": "bigint"}],
                            "data": [[1]]
                        }),
                    );
                }
                MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "id": "q-gen",
                        "columns": [{"name": "id", "type": "bigint"}],
                        "data": [[10]]
                    }),
                )
            }
        })
        .await;
        *port_cell.lock().unwrap() = port;

        let drv = Arc::new(
            TrinoPrestoDriver::connect(
                &base_cfg(test_engine, port),
                &ResolvedSecrets::default(),
                test_ssh(),
            )
            .await
            .unwrap(),
        );

        // 1. Relative nextUri + zero-row stream_read emits Columns once and returns Ok(0).
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let n = drv
            .stream_read("hive", ReadSource::Query("SELECT id FROM empty_t".into()), 5, tx)
            .await
            .unwrap();
        assert_eq!(n, 0);
        let first_batch = rx.recv().await.unwrap();
        assert!(matches!(first_batch, ReadBatch::Columns(_)));
        assert!(rx.recv().await.is_none());

        // 2. stream_read with ReadSource::Object generates filtered/sorted SQL cleanly.
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let n = drv
            .stream_read(
                "hive",
                ReadSource::Object {
                    object: "analytics.orders".into(),
                    filter: Some("id > 0".into()),
                    sort: vec![SortSpec {
                        column: "id".into(),
                        direction: SortDirection::Asc,
                    }],
                },
                5,
                tx,
            )
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert!(
            recorded
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.body.contains("SELECT * FROM \"analytics\".\"orders\" WHERE (id > 0) ORDER BY \"id\" ASC"))
        );

        // 3. Dropping stream_read receiver early triggers DELETE <nextUri>.
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(rx);
        let _ = drv
            .stream_read(
                "hive",
                ReadSource::Query("SELECT id FROM drop_stream_t".into()),
                5,
                tx,
            )
            .await
            .unwrap();
        let del = tokio::time::timeout(Duration::from_secs(2), delete_rx.recv())
            .await
            .expect("dropping stream receiver must DELETE nextUri")
            .unwrap();
        assert_eq!(del.target, "/v1/statement/executing/q-drop-stream/1");

        // 4. fetch_page with offset == 0 emits LIMIT without OFFSET.
        drv.fetch_page(
            "hive",
            PageRequest {
                object: "analytics.orders".into(),
                limit: 15,
                offset: 0,
                sort: vec![],
                filter: None,
                include_row_id: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            recorded
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.body.trim() == "SELECT * FROM \"analytics\".\"orders\" LIMIT 15")
        );

        // 5. get_schema single-object lookup and missing-object error.
        let one = drv
            .get_schema("hive", Some("analytics.orders"))
            .await
            .unwrap();
        assert_eq!(one.objects.len(), 1);
        assert_eq!(one.objects[0].name, "orders");
        assert!(matches!(
            drv.get_schema("hive", Some("analytics.nonexistent")).await,
            Err(MantaError::Driver(msg)) if msg.contains("object not found")
        ));

        // 6. execute_script honors X-Trino-Set-Catalog / X-Trino-Set-Schema across statements.
        drv.execute_script(
            "hive",
            &[
                "USE iceberg.warehouse".into(),
                "SELECT id FROM after_use".into(),
            ],
            false,
            None,
        )
        .await
        .unwrap();
        let after_use_req = recorded
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.body.contains("after_use"))
            .cloned()
            .expect("second script statement must execute");
        assert_eq!(
            after_use_req.header(&format!("{test_prefix}-catalog")),
            Some("iceberg")
        );
        assert_eq!(
            after_use_req.header(&format!("{test_prefix}-schema")),
            Some("warehouse")
        );

        // 7. Explicit cancel_query fires DELETE for active tracked query without duplicating on drop.
        let drv_c = drv.clone();
        let q_handle = tokio::spawn(async move {
            drv_c
                .execute_read("hive", "SELECT id FROM manual_cancel_t", None)
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), slow_started_rx)
            .await
            .unwrap()
            .unwrap();
        drv.cancel_query("q-manual").await.unwrap();
        let del = tokio::time::timeout(Duration::from_secs(2), delete_rx.recv())
            .await
            .expect("cancel_query must send DELETE")
            .unwrap();
        assert_eq!(del.target, "/v1/statement/executing/q-manual/1");
        q_handle.abort();

        // 8. close() drains active_queries and sends DELETE for still-running queries.
        let drv_close = drv.clone();
        let c_handle = tokio::spawn(async move {
            drv_close
                .execute_read("hive", "SELECT id FROM close_cancel_t", None)
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), close_started_rx)
            .await
            .unwrap()
            .unwrap();
        drv.close().await.unwrap();
        let del_close = tokio::time::timeout(Duration::from_secs(2), delete_rx.recv())
            .await
            .expect("close() must send DELETE for active queries")
            .unwrap();
        assert_eq!(del_close.target, "/v1/statement/executing/q-close/1");
        c_handle.abort();

        srv.abort();
    }

    #[test]
    fn origin_validator_supports_ipv6_loopback_and_rejects_mismatches() {
        let (test_engine, _, _) = default_test_flavor();
        let mut cfg = base_cfg(test_engine, 8080);
        cfg.host = Some("::1".into());
        cfg.port = Some(8080);
        let http = MantaHttpClient::from_config_with_tunnel_port(
            &cfg,
            &ResolvedSecrets::default(),
            "::1",
            8080,
            None,
        )
        .unwrap();

        let direct = OriginValidator::new(false, "[::1]", 8080, None);
        assert_eq!(
            direct
                .validate_and_rewrite("http://[::1]:8080/v1/statement/executing/q6/1?a=1", &http)
                .unwrap(),
            "http://[::1]:8080/v1/statement/executing/q6/1?a=1"
        );
        // Full-form IPv6 loopback compares equal via IpAddr equality.
        assert!(
            direct
                .validate_and_rewrite("http://[0:0:0:0:0:0:0:1]:8080/v1/statement/1", &http)
                .is_ok()
        );
        assert!(
            direct
                .validate_and_rewrite("http://[::1]:9090/v1/statement/1", &http)
                .is_err()
        );
        assert!(
            direct
                .validate_and_rewrite("http://[fe80::1]:8080/v1/statement/1", &http)
                .is_err()
        );
        assert!(
            direct
                .validate_and_rewrite("http://127.0.0.1:8080/v1/statement/1", &http)
                .is_err()
        );

        let tunneled = OriginValidator::new(true, "trino.example.test", 8443, Some(54321));
        assert!(
            tunneled
                .validate_and_rewrite("https://[::1]:54321/v1/statement/executing/q/1", &http)
                .is_ok()
        );
        assert!(
            tunneled
                .validate_and_rewrite("https://[::1]:9999/v1/statement/executing/q/1", &http)
                .is_err()
        );
    }

    #[tokio::test]
    async fn trino_stream_drop_while_blocked_on_page1_channel_fires_delete() {
        let (test_engine, _, _) = default_test_flavor();
        let port_cell = Arc::new(Mutex::new(0u16));
        let port_srv = port_cell.clone();
        let (delete_tx, delete_rx) = tokio::sync::oneshot::channel::<RecordedRequest>();
        let delete_tx = Arc::new(Mutex::new(Some(delete_tx)));

        let (port, _recorded, srv) = spawn_mock_server(move |req| {
            let port = *port_srv.lock().unwrap();
            let delete_tx = delete_tx.clone();
            async move {
                if req.method == "POST" && req.body.trim() == "SELECT 1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-ping",
                            "columns": [{"name": "_col0", "type": "integer"}],
                            "data": [[1]]
                        }),
                    );
                }
                if req.method == "POST" && req.body.contains("blocked_page1") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "id": "q-blocked",
                            "nextUri": format!("http://127.0.0.1:{port}/v1/statement/executing/q-blocked/1"),
                            "columns": [{"name": "id", "type": "bigint"}],
                            "data": [[1], [2]]
                        }),
                    );
                }
                if req.method == "DELETE" {
                    if let Some(tx) = delete_tx.lock().unwrap().take() {
                        let _ = tx.send(req);
                    }
                    return MockHttpReply::empty("204 No Content");
                }
                MockHttpReply::json(
                    "500 Internal Server Error",
                    serde_json::json!({"error": "unexpected"}),
                )
            }
        })
        .await;
        *port_cell.lock().unwrap() = port;

        let drv = Arc::new(
            TrinoPrestoDriver::connect(
                &base_cfg(test_engine, port),
                &ResolvedSecrets::default(),
                test_ssh(),
            )
            .await
            .unwrap(),
        );

        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let tx_obs = tx.clone();
        let drv_s = drv.clone();
        let handle = tokio::spawn(async move {
            drv_s
                .stream_read(
                    "hive",
                    ReadSource::Query("SELECT id FROM blocked_page1".into()),
                    1,
                    tx,
                )
                .await
        });

        // Wait until page 1 sends ReadBatch::Columns into the capacity-1 channel, then yields into
        // blocking on tx.send(ReadBatch::Rows).await while still on page 1.
        tokio::time::timeout(Duration::from_secs(2), async {
            while tx_obs.capacity() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("page 1 Columns send must fill channel(1)");
        drop(tx_obs);
        tokio::task::yield_now().await;

        handle.abort();
        let _ = handle.await;

        let del = tokio::time::timeout(Duration::from_secs(2), delete_rx)
            .await
            .expect("aborting stream_read blocked on page 1 tx.send must send DELETE")
            .unwrap();
        assert_eq!(del.target, "/v1/statement/executing/q-blocked/1");
        assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
        assert!(rx.recv().await.is_none());

        srv.abort();
    }
}
