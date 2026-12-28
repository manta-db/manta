//! Amazon Athena SigV4 JSON-RPC 1.1 driver (`AmazonAthena.*`).
//!
//! - Authentication: AWS `Profile`, `Env`, `StaticKeys` (from `ResolvedSecrets`), and `CliSso`
//!   (`aws configure export-credentials --format process`) via `cloud_auth`, signing every HTTP
//!   request with AWS Signature Version 4 (`AWS4-HMAC-SHA256`) and retrying once with refreshed
//!   credentials on `ExpiredTokenException` / `UnrecognizedClientException` / HTTP 401/403 for
//!   dynamic credential modes.
//! - Protocol: `POST https://athena.<region>.amazonaws.com/` (`amazonaws.com.cn` for `cn-*`)
//!   with `Content-Type: application/x-amz-json-1.1` and `X-Amz-Target: AmazonAthena.<Op>`.
//!   Supports `StartQueryExecution`, `GetQueryExecution` polling via `AsyncJobPoller`,
//!   `GetQueryResults` `NextToken` pagination (stripping Athena's page-1 synthetic header row on
//!   `SELECT`/`DML` queries while keeping `UTILITY`/`DDL` row 0 and all continuation pages), and
//!   `StopQueryExecution` on drop / `close()` / early stream receiver drop (`supports_cancel: true`).
//! - Pay-per-scan cost protection: zero-scan `ListDatabases` (`ping` / `list_databases`) and
//!   `ListTableMetadata` / `GetTableMetadata` (`get_schema`), and `fetch_page` skips
//!   `SELECT COUNT(*)` (`total_count: None`).

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{
    AwsAuthMode, ConnectionConfig, EngineKind, EngineOptions, ResolvedSecrets,
};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, FailedStatement,
    ImportBatchMsg, ObjectSchema, PageRequest, QueryResult, ReadBatch, ReadSource,
    RowImportOutcome, RowImportPlan, RowImportProgress, RowMutation, SchemaSummary,
    ScriptRunResult, ScriptStatementOutcome, SortDirection, SortSpec, SqlChunk, SqlImportOutcome,
    SqlImportProgress, SqlStreamMsg, Value, script_sql_preview,
};
use manta_core::{MantaError, Result};
use reqwest::header::{HeaderName, HeaderValue, USER_AGENT};
use reqwest::{StatusCode, Url};
use serde::Deserialize;

use crate::cloud_auth::{
    AwsCredentials, resolve_aws_credentials, sign_aws_http_request, validate_aws_region,
};
use crate::http::{AsyncCancelGuard, AsyncJobPoller, HttpResponse, MantaHttpClient, PollOutcome};
use crate::sql_util::{quote_ident, quote_qualified};
use crate::ssh::SshTunnelManager;

const ATHENA_SERVICE: &str = "athena";
const ATHENA_CONTENT_TYPE: &str = "application/x-amz-json-1.1";
const DEFAULT_ATHENA_PORT: u16 = 443;
const DEFAULT_WORKGROUP: &str = "primary";
const DEFAULT_CATALOG: &str = "AwsDataCatalog";
const ATHENA_MAX_RESULTS: usize = 1_000;
const ATHENA_MAX_METADATA_RESULTS: usize = 50;
const MAX_METADATA_PAGES: usize = 100;
const MAX_RESULT_PAGES: usize = 10_000;
const MAX_QUERY_EXECUTION_ID_LEN: usize = 256;
const MAX_ERROR_SNIPPET_CHARS: usize = 400;
const CLIENT_USER_AGENT: &str = concat!("manta/", env!("CARGO_PKG_VERSION"));

#[cfg(test)]
type TestCredRefresher = Arc<dyn Fn() -> Result<AwsCredentials> + Send + Sync>;

/// Amazon Athena JSON-RPC 1.1 driver adapter.
pub struct AthenaDriver {
    client: AthenaClient,
    workgroup: String,
    s3_output_location: Option<String>,
    catalog: String,
    default_database: Option<String>,
    poller: AsyncJobPoller,
    closed: AtomicBool,
}

#[derive(Clone)]
struct AthenaClient {
    http: Arc<MantaHttpClient>,
    auth: Arc<AthenaAuth>,
    region: String,
    active_queries: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    cancels_fired: Arc<AtomicU64>,
}

impl fmt::Debug for AthenaDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AthenaDriver")
            .field("base_url", &self.client.http.base_url())
            .field("region", &self.client.region)
            .field("workgroup", &self.workgroup)
            .field("s3_output_location", &self.s3_output_location)
            .field("catalog", &self.catalog)
            .field("default_database", &self.default_database)
            .field("auth", &self.client.auth)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish()
    }
}

impl fmt::Debug for AthenaClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AthenaClient")
            .field("base_url", &self.http.base_url())
            .field("region", &self.region)
            .field("auth", &self.auth)
            .finish()
    }
}

struct ExtractedAthenaOptions {
    region: String,
    workgroup: String,
    s3_output_location: Option<String>,
    catalog: String,
    auth_mode: AwsAuthMode,
    aws_profile: Option<String>,
}

struct ResolvedEndpoint {
    remote_host: String,
    remote_port: u16,
    tls_enabled: bool,
}

#[derive(Default)]
struct ConnectOverrides<'a> {
    base_url: Option<&'a str>,
    #[cfg(test)]
    cred_refresher: Option<TestCredRefresher>,
}

impl AthenaDriver {
    /// Connects to Amazon Athena using `EngineOptions::Athena` and verifies credentials with a
    /// zero-scan `ListDatabases` (`MaxResults: 1`) liveness probe.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        Self::connect_with_overrides(cfg, secrets, ssh, ConnectOverrides::default()).await
    }

    async fn connect_with_overrides(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
        overrides: ConnectOverrides<'_>,
    ) -> Result<Self> {
        let opts = extract_athena_options(cfg)?;
        let endpoint = resolve_endpoint(cfg, &opts.region, overrides.base_url)?;

        let mut cfg_eff = cfg.clone();
        cfg_eff.tls.enabled = endpoint.tls_enabled;

        let http = Arc::new(
            MantaHttpClient::from_config(
                &cfg_eff,
                secrets,
                &endpoint.remote_host,
                endpoint.remote_port,
                ssh,
            )
            .await?,
        );

        let auth = Arc::new(
            AthenaAuth::resolve(
                opts.auth_mode,
                opts.aws_profile.as_deref(),
                secrets,
                #[cfg(test)]
                overrides.cred_refresher,
            )
            .await?,
        );

        let driver = Self {
            client: AthenaClient {
                http,
                auth,
                region: opts.region,
                active_queries: Arc::new(Mutex::new(HashMap::new())),
                cancels_fired: Arc::new(AtomicU64::new(0)),
            },
            workgroup: opts.workgroup,
            s3_output_location: opts.s3_output_location,
            catalog: opts.catalog,
            default_database: clean_opt(cfg.default_database.as_deref()).map(str::to_string),
            poller: AsyncJobPoller::new(),
            closed: AtomicBool::new(false),
        };

        // Zero-scan liveness & SigV4 credential check.
        driver.ping().await?;

        Ok(driver)
    }

    /// Number of server-side `StopQueryExecution` cancellations fired (test/diagnostic hook).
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

    fn effective_database<'a>(&'a self, database: &'a str) -> Option<&'a str> {
        clean_opt(Some(database)).or(self.default_database.as_deref())
    }

    fn validate_read_query(sql: &str) -> Result<()> {
        let classification = QueryClassifier::classify(EngineKind::Athena, sql);
        if classification.kind != StatementKind::Read || classification.statement_count != 1 {
            return Err(MantaError::QueryRejected(format!(
                "Athena read-only execution rejected a non-read or multi-statement query: {}",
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

    /// Zero-scan liveness probe (`ListDatabases` with `MaxResults: 1`).
    async fn ping(&self) -> Result<()> {
        let payload = serde_json::json!({
            "CatalogName": self.catalog,
            "MaxResults": 1,
        });
        let _: ListDatabasesResponse = self
            .client
            .call_rpc("ListDatabases", &payload, true, "Athena ping failed")
            .await?;
        Ok(())
    }

    /// Starts a query execution, arms cancellation immediately, and polls `GetQueryExecution`
    /// until `SUCCEEDED`, returning `(query_execution_id, statement_type, done_flag, guard)`.
    async fn start_and_poll_query(
        &self,
        database: Option<&str>,
        sql: &str,
    ) -> Result<(String, Option<String>, Arc<AtomicBool>, AsyncCancelGuard)> {
        let mut payload = serde_json::Map::new();
        payload.insert("QueryString".into(), serde_json::Value::String(sql.into()));
        let mut ctx = serde_json::Map::new();
        ctx.insert(
            "Catalog".into(),
            serde_json::Value::String(self.catalog.clone()),
        );
        if let Some(db) = database.and_then(|s| clean_opt(Some(s))) {
            ctx.insert("Database".into(), serde_json::Value::String(db.into()));
        }
        payload.insert(
            "QueryExecutionContext".into(),
            serde_json::Value::Object(ctx),
        );
        payload.insert(
            "WorkGroup".into(),
            serde_json::Value::String(self.workgroup.clone()),
        );
        if let Some(out_loc) = self.s3_output_location.as_deref() {
            payload.insert(
                "ResultConfiguration".into(),
                serde_json::json!({ "OutputLocation": out_loc }),
            );
        }

        let started: StartQueryExecutionResponse = self
            .client
            .call_rpc(
                "StartQueryExecution",
                &serde_json::Value::Object(payload),
                false,
                "Athena StartQueryExecution failed",
            )
            .await?;

        let qid = started
            .query_execution_id
            .ok_or_else(|| {
                MantaError::Driver(
                    "Athena StartQueryExecution response missing QueryExecutionId".into(),
                )
            })?;
        validate_query_execution_id(&qid)?;

        // Arm cancellation guard IMMEDIATELY upon receiving QueryExecutionId.
        let (done_flag, guard) = self.client.arm_cancel(&qid)?;

        let client = self.client.clone();
        let qid_poll = qid.clone();
        let done_poll = done_flag.clone();
        let execution = self
            .poller
            .poll(guard, move || {
                let client = client.clone();
                let qid = qid_poll.clone();
                let done_flag = done_poll.clone();
                async move {
                    let body = serde_json::json!({ "QueryExecutionId": qid });
                    let resp: GetQueryExecutionResponse = match client
                        .call_rpc(
                            "GetQueryExecution",
                            &body,
                            true,
                            "Athena GetQueryExecution failed",
                        )
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => {
                            client.cancel_if_active(&qid, &done_flag).await;
                            return Err(e);
                        }
                    };

                    let exec = match resp.query_execution {
                        Some(e) => e,
                        None => {
                            client.cancel_if_active(&qid, &done_flag).await;
                            return Err(MantaError::Driver(
                                "Athena GetQueryExecution response missing QueryExecution".into(),
                            ));
                        }
                    };
                    let state = exec
                        .status
                        .as_ref()
                        .and_then(|s| s.state.as_deref())
                        .map(str::trim)
                        .unwrap_or("");

                    if state.eq_ignore_ascii_case("QUEUED") || state.eq_ignore_ascii_case("RUNNING")
                    {
                        Ok(PollOutcome::Pending)
                    } else if state.eq_ignore_ascii_case("SUCCEEDED") {
                        Ok(PollOutcome::Complete(exec))
                    } else if state.eq_ignore_ascii_case("CANCELLED") {
                        client.untrack(&qid, &done_flag);
                        Err(MantaError::Cancelled)
                    } else if state.eq_ignore_ascii_case("FAILED") {
                        client.untrack(&qid, &done_flag);
                        let reason = exec
                            .status
                            .as_ref()
                            .and_then(|s| s.state_change_reason.as_deref())
                            .and_then(|r| clean_opt(Some(r)))
                            .map(sanitize_snippet);
                        Err(MantaError::Driver(match reason {
                            Some(r) => format!("Athena query failed: {r}"),
                            None => "Athena query failed".into(),
                        }))
                    } else {
                        client.cancel_if_active(&qid, &done_flag).await;
                        Err(MantaError::Driver(format!(
                            "Athena query entered unexpected state: {}",
                            sanitize_snippet(state)
                        )))
                    }
                }
            })
            .await?;

        // Re-arm cancel guard for subsequent result pagination / streaming until completion.
        let guard2 = self.client.make_cancel_guard(&qid, done_flag.clone());
        Ok((qid, execution.statement_type, done_flag, guard2))
    }

    async fn execute_query_internal(
        &self,
        database: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let start = Instant::now();
        let (qid, statement_type, done_flag, mut guard) =
            self.start_and_poll_query(database, sql).await?;

        let expects_header = expects_synthetic_header_row(statement_type.as_deref(), sql);

        let mut col_specs: Vec<ColumnSpec> = Vec::new();
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut rows_affected = 0u64;
        let mut truncated = false;
        let mut next_token: Option<String> = None;

        for page_index in 0..MAX_RESULT_PAGES {
            let max_results = compute_page_max_results(page_index, expects_header, limit, rows.len());
            let mut body = serde_json::Map::new();
            body.insert(
                "QueryExecutionId".into(),
                serde_json::Value::String(qid.clone()),
            );
            body.insert(
                "MaxResults".into(),
                serde_json::Value::Number((max_results as u64).into()),
            );
            if let Some(tok) = next_token.as_deref() {
                body.insert("NextToken".into(), serde_json::Value::String(tok.into()));
            }

            let page: GetQueryResultsResponse = match self
                .client
                .call_rpc(
                    "GetQueryResults",
                    &serde_json::Value::Object(body),
                    true,
                    "Athena GetQueryResults failed",
                )
                .await
            {
                Ok(p) => p,
                Err(err) if page_index == 0 && is_no_results_error(&err) => {
                    self.client.untrack(&qid, &done_flag);
                    guard.finish();
                    return Ok(QueryResult {
                        columns: Vec::new(),
                        rows: Vec::new(),
                        rows_affected: 0,
                        execution_time_ms: start.elapsed().as_millis() as u64,
                        truncated: false,
                        total_count: None,
                        row_ids: Vec::new(),
                    });
                }
                Err(err) => {
                    self.client.untrack(&qid, &done_flag);
                    guard.finish();
                    return Err(err);
                }
            };

            if let Some(uc) = page.update_count
                && uc > 0
            {
                rows_affected = uc as u64;
            }

            if let Some(rs) = page.result_set {
                if col_specs.is_empty()
                    && let Some(meta) = rs.result_set_metadata
                {
                    col_specs = build_column_specs(meta.column_info);
                }

                let mut raw_rows = rs.rows.into_iter();
                if page_index == 0
                    && let Some(first_row) = raw_rows.next()
                {
                    let strip = should_strip_first_row(
                        statement_type.as_deref(),
                        sql,
                        &first_row,
                        &col_specs,
                    );
                    if !strip {
                        append_decoded_row(&col_specs, first_row, limit, &mut rows, &mut truncated);
                    }
                }

                for raw_row in raw_rows {
                    if !append_decoded_row(&col_specs, raw_row, limit, &mut rows, &mut truncated) {
                        break;
                    }
                }
            }

            let page_next = page
                .next_token
                .as_deref()
                .and_then(|t| clean_opt(Some(t)))
                .map(str::to_string);

            if let Some(lim) = limit
                && rows.len() >= lim
            {
                if page_next.is_some() {
                    truncated = true;
                }
                break;
            }

            match page_next {
                Some(tok) => {
                    if page_index + 1 >= MAX_RESULT_PAGES {
                        truncated = true;
                        break;
                    }
                    next_token = Some(tok);
                }
                None => break,
            }
        }

        self.client.untrack(&qid, &done_flag);
        guard.finish();

        Ok(QueryResult {
            columns: col_specs.into_iter().map(|c| c.info).collect(),
            rows,
            rows_affected,
            execution_time_ms: start.elapsed().as_millis() as u64,
            truncated,
            total_count: None,
            row_ids: Vec::new(),
        })
    }

    async fn execute_read_internal(
        &self,
        database: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        self.ensure_open()?;
        Self::validate_read_query(sql)?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.execute_query_internal(database, clean, limit).await
    }

    async fn execute_write_internal(
        &self,
        database: Option<&str>,
        sql: &str,
    ) -> Result<QueryResult> {
        self.ensure_open()?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.execute_query_internal(database, clean, None).await
    }

    async fn stream_query(
        &self,
        database: Option<&str>,
        sql: &str,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        let batch_size = batch.max(1);
        let (qid, statement_type, done_flag, mut guard) =
            self.start_and_poll_query(database, sql).await?;

        let mut col_specs: Vec<ColumnSpec> = Vec::new();
        let mut columns_sent = false;
        let mut pending: Vec<Vec<Value>> = Vec::with_capacity(batch_size.min(1024));
        let mut sent = 0u64;
        let mut next_token: Option<String> = None;

        for page_index in 0..MAX_RESULT_PAGES {
            let mut body = serde_json::Map::new();
            body.insert(
                "QueryExecutionId".into(),
                serde_json::Value::String(qid.clone()),
            );
            body.insert(
                "MaxResults".into(),
                serde_json::Value::Number((ATHENA_MAX_RESULTS as u64).into()),
            );
            if let Some(tok) = next_token.as_deref() {
                body.insert("NextToken".into(), serde_json::Value::String(tok.into()));
            }

            let page: GetQueryResultsResponse = match self
                .client
                .call_rpc(
                    "GetQueryResults",
                    &serde_json::Value::Object(body),
                    true,
                    "Athena GetQueryResults failed",
                )
                .await
            {
                Ok(p) => p,
                Err(err) => {
                    self.client.untrack(&qid, &done_flag);
                    guard.finish();
                    return Err(err);
                }
            };

            if let Some(rs) = page.result_set {
                if col_specs.is_empty()
                    && let Some(meta) = rs.result_set_metadata
                {
                    col_specs = build_column_specs(meta.column_info);
                }

                if !columns_sent {
                    let col_infos: Vec<ColumnInfo> =
                        col_specs.iter().map(|c| c.info.clone()).collect();
                    if tx.send(ReadBatch::Columns(col_infos)).await.is_err() {
                        self.cancel_if_active(&qid, &done_flag).await;
                        guard.finish();
                        return Ok(0);
                    }
                    columns_sent = true;
                }

                let mut raw_rows = rs.rows.into_iter();
                if page_index == 0
                    && let Some(first_row) = raw_rows.next()
                    && !should_strip_first_row(
                        statement_type.as_deref(),
                        sql,
                        &first_row,
                        &col_specs,
                    )
                {
                    pending.push(decode_athena_row(&col_specs, first_row));
                    if pending.len() >= batch_size {
                        let chunk =
                            std::mem::replace(&mut pending, Vec::with_capacity(batch_size.min(1024)));
                        let n = chunk.len() as u64;
                        if tx.send(ReadBatch::Rows(chunk)).await.is_err() {
                            self.cancel_if_active(&qid, &done_flag).await;
                            guard.finish();
                            return Ok(sent);
                        }
                        sent += n;
                    }
                }

                for raw_row in raw_rows {
                    pending.push(decode_athena_row(&col_specs, raw_row));
                    if pending.len() >= batch_size {
                        let chunk =
                            std::mem::replace(&mut pending, Vec::with_capacity(batch_size.min(1024)));
                        let n = chunk.len() as u64;
                        if tx.send(ReadBatch::Rows(chunk)).await.is_err() {
                            self.cancel_if_active(&qid, &done_flag).await;
                            guard.finish();
                            return Ok(sent);
                        }
                        sent += n;
                    }
                }
            } else if !columns_sent {
                if tx.send(ReadBatch::Columns(Vec::new())).await.is_err() {
                    self.cancel_if_active(&qid, &done_flag).await;
                    guard.finish();
                    return Ok(0);
                }
                columns_sent = true;
            }

            let page_next = page
                .next_token
                .as_deref()
                .and_then(|t| clean_opt(Some(t)))
                .map(str::to_string);
            match page_next {
                Some(tok) => {
                    if page_index + 1 >= MAX_RESULT_PAGES {
                        self.cancel_if_active(&qid, &done_flag).await;
                        guard.finish();
                        return Err(MantaError::Driver(format!(
                            "Athena query result exceeded maximum page limit ({MAX_RESULT_PAGES})"
                        )));
                    }
                    if tx.is_closed() {
                        self.cancel_if_active(&qid, &done_flag).await;
                        guard.finish();
                        return Ok(sent);
                    }
                    next_token = Some(tok);
                }
                None => break,
            }
        }

        if !pending.is_empty() {
            let n = pending.len() as u64;
            if tx.send(ReadBatch::Rows(pending)).await.is_ok() {
                sent += n;
            }
        }

        self.client.untrack(&qid, &done_flag);
        guard.finish();
        Ok(sent)
    }

    async fn cancel_if_active(&self, qid: &str, done_flag: &AtomicBool) {
        self.client.cancel_if_active(qid, done_flag).await;
    }

    async fn list_table_metadata_all(&self, db: &str) -> Result<Vec<ObjectSchema>> {
        let mut objects = Vec::new();
        let mut next_token: Option<String> = None;

        for _ in 0..MAX_METADATA_PAGES {
            let mut body = serde_json::Map::new();
            body.insert(
                "CatalogName".into(),
                serde_json::Value::String(self.catalog.clone()),
            );
            body.insert("DatabaseName".into(), serde_json::Value::String(db.into()));
            body.insert(
                "MaxResults".into(),
                serde_json::Value::Number((ATHENA_MAX_METADATA_RESULTS as u64).into()),
            );
            if let Some(tok) = next_token.as_deref() {
                body.insert("NextToken".into(), serde_json::Value::String(tok.into()));
            }

            let resp: ListTableMetadataResponse = self
                .client
                .call_rpc(
                    "ListTableMetadata",
                    &serde_json::Value::Object(body),
                    true,
                    "Athena ListTableMetadata failed",
                )
                .await?;

            for meta in resp.table_metadata_list {
                if let Some(obj) = map_table_metadata(meta) {
                    objects.push(obj);
                }
            }

            next_token = resp
                .next_token
                .as_deref()
                .and_then(|t| clean_opt(Some(t)))
                .map(str::to_string);
            if next_token.is_none() {
                break;
            }
        }

        Ok(objects)
    }
}

#[async_trait]
impl DriverAdapter for AthenaDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::Athena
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
        self.ensure_open()?;
        let mut databases = Vec::new();
        let mut next_token: Option<String> = None;

        for _ in 0..MAX_METADATA_PAGES {
            let mut body = serde_json::Map::new();
            body.insert(
                "CatalogName".into(),
                serde_json::Value::String(self.catalog.clone()),
            );
            body.insert(
                "MaxResults".into(),
                serde_json::Value::Number((ATHENA_MAX_METADATA_RESULTS as u64).into()),
            );
            if let Some(tok) = next_token.as_deref() {
                body.insert("NextToken".into(), serde_json::Value::String(tok.into()));
            }

            let resp: ListDatabasesResponse = self
                .client
                .call_rpc(
                    "ListDatabases",
                    &serde_json::Value::Object(body),
                    true,
                    "Athena ListDatabases failed",
                )
                .await?;

            for db in resp.database_list {
                if let Some(name) = db.name.as_deref().and_then(|n| clean_opt(Some(n))) {
                    databases.push(name.to_string());
                }
            }

            next_token = resp
                .next_token
                .as_deref()
                .and_then(|t| clean_opt(Some(t)))
                .map(str::to_string);
            if next_token.is_none() {
                break;
            }
        }

        Ok(databases)
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        self.ensure_open()?;
        let (obj_db, table_opt) = match object.and_then(|o| clean_opt(Some(o))) {
            Some(obj) => {
                let (d, t) = split_athena_object(obj);
                (d, Some(t))
            }
            None => (None, None),
        };
        let db = obj_db
            .or_else(|| self.effective_database(database))
            .ok_or_else(|| MantaError::Driver("no Athena database selected".into()))?;

        if let Some(table_name) = table_opt {
            let body = serde_json::json!({
                "CatalogName": self.catalog,
                "DatabaseName": db,
                "TableName": table_name,
            });
            match self
                .client
                .call_rpc_raw(
                    "GetTableMetadata",
                    &body,
                    true,
                    "Athena GetTableMetadata failed",
                )
                .await
            {
                Ok(resp) => {
                    let parsed: GetTableMetadataResponse = resp.json()?;
                    let obj = parsed.table_metadata.and_then(map_table_metadata).ok_or_else(
                        || {
                            MantaError::Driver(format!(
                                "object not found: {}",
                                object.unwrap_or(table_name)
                            ))
                        },
                    )?;
                    return Ok(SchemaSummary {
                        database: db.to_string(),
                        objects: vec![obj],
                    });
                }
                Err(RpcCallError::Aws { code, err }) => {
                    if matches!(
                        code.as_deref().map(str::to_ascii_lowercase).as_deref(),
                        Some("unknownoperationexception")
                    ) {
                        let all = self.list_table_metadata_all(db).await?;
                        let matched: Vec<ObjectSchema> = all
                            .into_iter()
                            .filter(|o| o.name.eq_ignore_ascii_case(table_name))
                            .collect();
                        if matched.is_empty() {
                            return Err(MantaError::Driver(format!(
                                "object not found: {}",
                                object.unwrap_or(table_name)
                            )));
                        }
                        return Ok(SchemaSummary {
                            database: db.to_string(),
                            objects: matched,
                        });
                    }
                    if matches!(
                        code.as_deref().map(str::to_ascii_lowercase).as_deref(),
                        Some(
                            "entitynotfoundexception"
                                | "resourcenotfoundexception"
                                | "metadataexception"
                        )
                    ) {
                        return Err(MantaError::Driver(format!(
                            "object not found: {}",
                            object.unwrap_or(table_name)
                        )));
                    }
                    return Err(err);
                }
                Err(RpcCallError::Other(err)) => return Err(err),
            }
        }

        let objects = self.list_table_metadata_all(db).await?;
        Ok(SchemaSummary {
            database: db.to_string(),
            objects,
        })
    }

    async fn view_definition(
        &self,
        database: &str,
        _schema: Option<&str>,
        name: &str,
    ) -> Result<Option<String>> {
        self.ensure_open()?;
        let (obj_db, bare_name) = split_athena_object(name.trim());
        let db = obj_db.or_else(|| self.effective_database(database));
        let target = quote_qualified(EngineKind::Athena, db, bare_name);
        let sql = format!("SHOW CREATE VIEW {target}");
        match self.execute_read_internal(db, &sql, None).await {
            Ok(res) => {
                let mut lines = Vec::new();
                for row in res.rows {
                    if let Some(val) = row.first()
                        && !matches!(val, Value::Null)
                    {
                        lines.push(val.to_string());
                    }
                }
                let joined = lines.join("\n");
                let trimmed = joined.trim();
                Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
            }
            Err(e @ (MantaError::Auth(_) | MantaError::Connection(_))) => Err(e),
            Err(_) => Ok(None),
        }
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        self.ensure_open()?;
        let (obj_db, table) = split_athena_object(&req.object);
        let db = obj_db.or_else(|| self.effective_database(database));
        let page_sql = build_athena_page_sql(db, table, &req);

        // Layer 2 read safety guard: classify BEFORE any HTTP call.
        Self::validate_read_query(&page_sql)?;
        let clean = Self::prepare_statement_sql(&page_sql)?;

        // Pay-per-scan cost protection: run ONLY the paginated SELECT and skip SELECT COUNT(*).
        let mut res = self
            .execute_query_internal(db, clean, Some(req.limit))
            .await?;
        res.total_count = None;
        Ok(res)
    }

    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let db = self.effective_database(database);
        self.execute_read_internal(db, query, limit).await
    }

    async fn stream_read(
        &self,
        database: &str,
        source: ReadSource,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        self.ensure_open()?;
        let (sql, db) = match source {
            ReadSource::Query(sql) => (sql, self.effective_database(database).map(str::to_string)),
            ReadSource::Object {
                object,
                filter,
                sort,
            } => {
                let (obj_db, table) = split_athena_object(&object);
                let db = obj_db
                    .map(str::to_string)
                    .or_else(|| self.effective_database(database).map(str::to_string));
                let sql = build_athena_select_sql(db.as_deref(), table, filter.as_deref(), &sort);
                (sql, db)
            }
        };

        Self::validate_read_query(&sql)?;
        let clean = Self::prepare_statement_sql(&sql)?;
        self.stream_query(db.as_deref(), clean, batch, tx).await
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let db = self.effective_database(database);
        self.execute_write_internal(db, statement).await
    }

    async fn apply_edits(&self, _database: &str, _table: &str, _edits: &[CellEdit]) -> Result<u64> {
        Err(MantaError::Unsupported(
            "Amazon Athena does not support inline cell editing; use the Query editor instead"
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
            "Amazon Athena does not support OLTP row mutations; use the Query editor instead"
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
            "Amazon Athena does not support OLTP row-by-row import; stage files in S3 and run DDL/INSERT/CTAS via SQL"
                .into(),
        ))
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
            return Err(MantaError::Unsupported(
                "Amazon Athena does not support single-transaction SQL import; disable single_transaction"
                    .into(),
            ));
        }

        let db = self.effective_database(database);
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
                    match self.execute_write_internal(db, &sql).await {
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
        database: &str,
        statements: &[String],
        wrap_tx: bool,
        row_limit: Option<usize>,
    ) -> Result<ScriptRunResult> {
        self.ensure_open()?;
        if wrap_tx {
            return Err(MantaError::Unsupported(
                "Amazon Athena does not support multi-statement transaction wrapping; run scripts without wrap_tx"
                    .into(),
            ));
        }
        if statements.is_empty() {
            return Ok(ScriptRunResult::default());
        }

        let db = self.effective_database(database);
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
                .execute_query_internal(db, clean, row_limit)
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
        let active: Vec<(String, Arc<AtomicBool>)> = {
            self.client
                .active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .collect()
        };
        for (qid, done_flag) in active {
            if !done_flag.swap(true, Ordering::SeqCst) {
                send_athena_stop(
                    &self.client.http,
                    &self.client.auth,
                    &self.client.region,
                    &qid,
                    &self.client.cancels_fired,
                )
                .await;
            }
        }
        Ok(())
    }
}

// ============================================================================
// AWS Credentials & Single-Flight Refresh
// ============================================================================

struct AthenaAuth {
    mode: AwsAuthMode,
    aws_profile: Option<String>,
    cached: tokio::sync::Mutex<AwsCredentials>,
    #[cfg(test)]
    cred_refresher: Option<TestCredRefresher>,
}

impl fmt::Debug for AthenaAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AthenaAuth")
            .field("mode", &self.mode)
            .field("aws_profile", &self.aws_profile)
            .field("credentials", &"<redacted>")
            .finish()
    }
}

impl AthenaAuth {
    async fn resolve(
        mode: AwsAuthMode,
        aws_profile: Option<&str>,
        secrets: &ResolvedSecrets,
        #[cfg(test)] cred_refresher: Option<TestCredRefresher>,
    ) -> Result<Self> {
        let profile_owned = clean_opt(aws_profile).map(str::to_string);
        let creds = resolve_credentials_async(mode, profile_owned.clone(), secrets.clone()).await?;
        Ok(Self {
            mode,
            aws_profile: profile_owned,
            cached: tokio::sync::Mutex::new(creds),
            #[cfg(test)]
            cred_refresher,
        })
    }

    async fn current_credentials(&self) -> AwsCredentials {
        self.cached.lock().await.clone()
    }

    /// Re-resolves credentials once on `ExpiredTokenException` / `UnrecognizedClientException` /
    /// HTTP 401/403 for dynamic AWS auth modes (`Env`, `Profile`, `CliSso`).
    async fn refresh_after_auth_error(
        &self,
        failed: &AwsCredentials,
    ) -> Result<Option<AwsCredentials>> {
        let mut guard = self.cached.lock().await;
        if *guard != *failed {
            return Ok(Some(guard.clone()));
        }

        #[cfg(test)]
        if let Some(ref refresher) = self.cred_refresher {
            let fresh = refresher()?;
            *guard = fresh.clone();
            return Ok(Some(fresh));
        }

        match self.mode {
            AwsAuthMode::StaticKeys => Ok(None),
            AwsAuthMode::Env | AwsAuthMode::Profile | AwsAuthMode::CliSso => {
                let fresh = resolve_credentials_async(
                    self.mode,
                    self.aws_profile.clone(),
                    ResolvedSecrets::default(),
                )
                .await?;
                *guard = fresh.clone();
                Ok(Some(fresh))
            }
        }
    }
}

async fn resolve_credentials_async(
    mode: AwsAuthMode,
    profile: Option<String>,
    secrets: ResolvedSecrets,
) -> Result<AwsCredentials> {
    match mode {
        AwsAuthMode::StaticKeys | AwsAuthMode::Env => {
            resolve_aws_credentials(mode, profile.as_deref(), &secrets)
        }
        AwsAuthMode::Profile | AwsAuthMode::CliSso => {
            tokio::task::spawn_blocking(move || {
                resolve_aws_credentials(mode, profile.as_deref(), &secrets)
            })
            .await
            .map_err(|e| MantaError::Auth(format!("AWS credential resolution task failed: {e}")))?
        }
    }
}

// ============================================================================
// AWS SigV4 JSON-RPC 1.1 Transport & Cancellation
// ============================================================================

enum RpcCallError {
    Aws {
        code: Option<String>,
        err: MantaError,
    },
    Other(MantaError),
}

impl From<RpcCallError> for MantaError {
    fn from(value: RpcCallError) -> Self {
        match value {
            RpcCallError::Aws { err, .. } | RpcCallError::Other(err) => err,
        }
    }
}

impl AthenaClient {
    fn endpoint_url(&self) -> String {
        format!("{}/", self.http.base_url().trim_end_matches('/'))
    }

    async fn call_rpc<T: serde::de::DeserializeOwned>(
        &self,
        operation: &str,
        payload: &serde_json::Value,
        retry_idempotent: bool,
        context: &str,
    ) -> Result<T> {
        let resp = self
            .call_rpc_raw(operation, payload, retry_idempotent, context)
            .await
            .map_err(MantaError::from)?;
        resp.json()
    }

    async fn call_rpc_raw(
        &self,
        operation: &str,
        payload: &serde_json::Value,
        retry_idempotent: bool,
        context: &str,
    ) -> std::result::Result<HttpResponse, RpcCallError> {
        let url = self.endpoint_url();
        let body_bytes = serde_json::to_vec(payload)
            .map_err(|e| RpcCallError::Other(MantaError::Driver(format!("{context}: {e}"))))?;
        let base_headers = vec![
            ("Content-Type".to_string(), ATHENA_CONTENT_TYPE.to_string()),
            ("X-Amz-Target".to_string(), format!("AmazonAthena.{operation}")),
        ];

        let mut creds = self.auth.current_credentials().await;
        for attempt in 0..2 {
            let signed_headers = sign_aws_http_request(
                &creds,
                &self.region,
                ATHENA_SERVICE,
                "POST",
                &url,
                &base_headers,
                &body_bytes,
            )
            .map_err(RpcCallError::Other)?;

            let mut req = self
                .http
                .client()
                .post(&url)
                .header(USER_AGENT, CLIENT_USER_AGENT);
            for (k, v) in signed_headers {
                let name = HeaderName::from_bytes(k.as_bytes()).map_err(|_| {
                    RpcCallError::Other(MantaError::Auth(
                        "Invalid AWS SigV4 header name".into(),
                    ))
                })?;
                let val = HeaderValue::from_str(&v).map_err(|_| {
                    RpcCallError::Other(MantaError::Auth(
                        "Invalid AWS SigV4 header value".into(),
                    ))
                })?;
                req = req.header(name, val);
            }
            req = req.body(body_bytes.clone());

            let resp = self
                .http
                .send_bounded(req, retry_idempotent)
                .await
                .map_err(RpcCallError::Other)?;
            if resp.is_success() {
                return Ok(resp);
            }

            let (code, err) = parse_aws_rpc_error(&resp, context);
            if attempt == 0 && should_retry_credentials(resp.status, code.as_deref()) {
                match self.auth.refresh_after_auth_error(&creds).await {
                    Ok(Some(fresh)) => {
                        creds = fresh;
                        continue;
                    }
                    Ok(None) => return Err(RpcCallError::Aws { code, err }),
                    Err(_) => return Err(RpcCallError::Aws { code, err }),
                }
            }

            return Err(RpcCallError::Aws { code, err });
        }
        unreachable!("loop returns within two attempts")
    }

    fn arm_cancel(&self, qid: &str) -> Result<(Arc<AtomicBool>, AsyncCancelGuard)> {
        validate_query_execution_id(qid)?;
        let done_flag = Arc::new(AtomicBool::new(false));
        {
            self.active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(qid.to_string(), done_flag.clone());
        }
        let guard = self.make_cancel_guard(qid, done_flag.clone());
        Ok((done_flag, guard))
    }

    fn make_cancel_guard(&self, qid: &str, done_flag: Arc<AtomicBool>) -> AsyncCancelGuard {
        let http = self.http.clone();
        let auth = self.auth.clone();
        let region = self.region.clone();
        let id = qid.to_string();
        let active_queries = self.active_queries.clone();
        let cancels_fired = self.cancels_fired.clone();
        AsyncCancelGuard::new(move || async move {
            active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            if !done_flag.swap(true, Ordering::SeqCst) {
                send_athena_stop(&http, &auth, &region, &id, &cancels_fired).await;
            }
        })
    }

    fn untrack(&self, qid: &str, done_flag: &AtomicBool) {
        done_flag.store(true, Ordering::SeqCst);
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(qid);
    }

    fn claim_cancel(&self, qid: &str, done_flag: &AtomicBool) -> bool {
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(qid);
        !done_flag.swap(true, Ordering::SeqCst)
    }

    async fn cancel_if_active(&self, qid: &str, done_flag: &AtomicBool) {
        if self.claim_cancel(qid, done_flag) {
            send_athena_stop(&self.http, &self.auth, &self.region, qid, &self.cancels_fired).await;
        }
    }
}

async fn send_athena_stop(
    http: &MantaHttpClient,
    auth: &AthenaAuth,
    region: &str,
    qid: &str,
    cancels_fired: &AtomicU64,
) {
    if validate_query_execution_id(qid).is_err() {
        return;
    }
    cancels_fired.fetch_add(1, Ordering::SeqCst);
    let url = format!("{}/", http.base_url().trim_end_matches('/'));
    let payload = serde_json::json!({ "QueryExecutionId": qid });
    let Ok(body_bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    let base_headers = vec![
        ("Content-Type".to_string(), ATHENA_CONTENT_TYPE.to_string()),
        (
            "X-Amz-Target".to_string(),
            "AmazonAthena.StopQueryExecution".to_string(),
        ),
    ];
    let creds = auth.current_credentials().await;
    let Ok(signed_headers) = sign_aws_http_request(
        &creds,
        region,
        ATHENA_SERVICE,
        "POST",
        &url,
        &base_headers,
        &body_bytes,
    ) else {
        return;
    };
    let mut req = http
        .client()
        .post(&url)
        .header(USER_AGENT, CLIENT_USER_AGENT);
    for (k, v) in signed_headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            req = req.header(name, val);
        }
    }
    let _ = http.send_bounded(req.body(body_bytes), false).await;
}

// ============================================================================
// AWS JSON-RPC Error Mapping
// ============================================================================

#[derive(Debug, Deserialize)]
struct AwsRpcErrorPayload {
    #[serde(rename = "__type", default)]
    err_type: Option<String>,
    #[serde(rename = "Message", alias = "message", default)]
    message: Option<String>,
}

fn short_aws_error_code(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let after_hash = trimmed.rsplit('#').next().unwrap_or(trimmed);
    let before_colon = after_hash.split(':').next().unwrap_or(after_hash).trim();
    (!before_colon.is_empty()).then(|| before_colon.to_string())
}

fn is_aws_auth_error_code(code: &str) -> bool {
    matches!(
        code.to_ascii_lowercase().as_str(),
        "unrecognizedclientexception"
            | "invalidsignatureexception"
            | "expiredtokenexception"
            | "expiredtoken"
            | "accessdeniedexception"
            | "accessdenied"
            | "incompletesignature"
            | "invalidclienttokenid"
            | "missingauthenticationtokenexception"
            | "signaturedoesnotmatch"
    )
}

fn should_retry_credentials(status: StatusCode, code: Option<&str>) -> bool {
    if code.is_some_and(|c| {
        matches!(
            c.to_ascii_lowercase().as_str(),
            "accessdeniedexception" | "accessdenied"
        )
    }) {
        return false;
    }
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return true;
    }
    code.is_some_and(|c| {
        matches!(
            c.to_ascii_lowercase().as_str(),
            "expiredtokenexception"
                | "expiredtoken"
                | "unrecognizedclientexception"
                | "invalidclienttokenid"
        )
    })
}

fn parse_aws_rpc_error(resp: &HttpResponse, context: &str) -> (Option<String>, MantaError) {
    let header_code = resp
        .headers
        .get("x-amzn-errortype")
        .and_then(|v| v.to_str().ok())
        .and_then(short_aws_error_code);

    let (body_code, body_msg) = match resp.json::<AwsRpcErrorPayload>() {
        Ok(parsed) => (
            parsed.err_type.as_deref().and_then(short_aws_error_code),
            parsed
                .message
                .as_deref()
                .and_then(|m| clean_opt(Some(m)))
                .map(sanitize_snippet),
        ),
        Err(_) => (None, None),
    };

    let code = body_code.or(header_code);
    let is_auth = matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        || code.as_deref().is_some_and(is_aws_auth_error_code);

    let full_msg = match (code.as_deref(), body_msg.as_deref()) {
        (Some(c), Some(m)) => format!("{context} ({c}): {m}"),
        (Some(c), None) => format!("{context} ({c}): HTTP {}", resp.status.as_u16()),
        (None, Some(m)) => format!("{context}: {m}"),
        (None, None) => {
            let snippet = sanitize_snippet(&resp.text_lossy());
            if snippet.is_empty() {
                format!("{context}: HTTP {}", resp.status.as_u16())
            } else {
                format!("{context} (HTTP {}): {snippet}", resp.status.as_u16())
            }
        }
    };

    let err = if is_auth {
        MantaError::Auth(full_msg)
    } else {
        MantaError::Driver(full_msg)
    };
    (code, err)
}

fn is_no_results_error(err: &MantaError) -> bool {
    match err {
        MantaError::Driver(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.contains("did not return results")
                || lower.contains("does not return results")
                || (lower.contains("invalidrequestexception") && lower.contains("no result"))
        }
        _ => false,
    }
}

// ============================================================================
// Athena JSON-RPC Wire Types
// ============================================================================

#[derive(Debug, Deserialize)]
struct ListDatabasesResponse {
    #[serde(rename = "DatabaseList", default)]
    database_list: Vec<AthenaDatabase>,
    #[serde(rename = "NextToken", default)]
    next_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AthenaDatabase {
    #[serde(rename = "Name", default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ListTableMetadataResponse {
    #[serde(rename = "TableMetadataList", default)]
    table_metadata_list: Vec<AthenaTableMetadata>,
    #[serde(rename = "NextToken", default)]
    next_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GetTableMetadataResponse {
    #[serde(rename = "TableMetadata", default)]
    table_metadata: Option<AthenaTableMetadata>,
}

#[derive(Debug, Deserialize)]
struct AthenaTableMetadata {
    #[serde(rename = "Name", default)]
    name: Option<String>,
    #[serde(rename = "TableType", default)]
    table_type: Option<String>,
    #[serde(rename = "Columns", default)]
    columns: Vec<AthenaMetaColumn>,
    #[serde(rename = "PartitionKeys", default)]
    partition_keys: Vec<AthenaMetaColumn>,
}

#[derive(Debug, Deserialize)]
struct AthenaMetaColumn {
    #[serde(rename = "Name", default)]
    name: Option<String>,
    #[serde(rename = "Type", default)]
    col_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StartQueryExecutionResponse {
    #[serde(rename = "QueryExecutionId", default)]
    query_execution_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GetQueryExecutionResponse {
    #[serde(rename = "QueryExecution", default)]
    query_execution: Option<AthenaQueryExecution>,
}

#[derive(Debug, Deserialize)]
struct AthenaQueryExecution {
    #[serde(rename = "StatementType", default)]
    statement_type: Option<String>,
    #[serde(rename = "Status", default)]
    status: Option<AthenaQueryStatus>,
}

#[derive(Debug, Deserialize)]
struct AthenaQueryStatus {
    #[serde(rename = "State", default)]
    state: Option<String>,
    #[serde(rename = "StateChangeReason", default)]
    state_change_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GetQueryResultsResponse {
    #[serde(rename = "UpdateCount", default)]
    update_count: Option<i64>,
    #[serde(rename = "ResultSet", default)]
    result_set: Option<AthenaResultSet>,
    #[serde(rename = "NextToken", default)]
    next_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AthenaResultSet {
    #[serde(rename = "Rows", default)]
    rows: Vec<AthenaRow>,
    #[serde(rename = "ResultSetMetadata", default)]
    result_set_metadata: Option<AthenaResultSetMetadata>,
}

#[derive(Debug, Deserialize)]
struct AthenaResultSetMetadata {
    #[serde(rename = "ColumnInfo", default)]
    column_info: Vec<AthenaColumnInfo>,
}

#[derive(Debug, Deserialize)]
struct AthenaColumnInfo {
    #[serde(rename = "Name", default)]
    name: Option<String>,
    #[serde(rename = "Label", default)]
    label: Option<String>,
    #[serde(rename = "Type", default)]
    col_type: Option<String>,
    #[serde(rename = "Nullable", default)]
    nullable: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AthenaRow {
    #[serde(rename = "Data", default)]
    data: Vec<AthenaDatum>,
}

#[derive(Debug, Deserialize)]
struct AthenaDatum {
    #[serde(rename = "VarCharValue", default)]
    var_char_value: Option<String>,
}

#[derive(Debug, Clone)]
struct ColumnSpec {
    info: ColumnInfo,
    raw_name: String,
    raw_label: String,
    type_name: String,
}

// ============================================================================
// Synthetic Header Stripping, Pagination & Typed Value Decoding
// ============================================================================

fn expects_synthetic_header_row(statement_type: Option<&str>, sql: &str) -> bool {
    match statement_type.and_then(|s| clean_opt(Some(s))) {
        Some(st) => st.eq_ignore_ascii_case("DML"),
        None => sql_starts_with_select_like(sql),
    }
}

fn should_strip_first_row(
    statement_type: Option<&str>,
    sql: &str,
    first_row: &AthenaRow,
    col_specs: &[ColumnSpec],
) -> bool {
    match statement_type.and_then(|s| clean_opt(Some(s))) {
        Some(st) => st.eq_ignore_ascii_case("DML"),
        None => sql_starts_with_select_like(sql) && row_matches_column_headers(first_row, col_specs),
    }
}

fn sql_starts_with_select_like(sql: &str) -> bool {
    let Some(kw) = leading_sql_keyword(sql) else {
        return false;
    };
    kw.eq_ignore_ascii_case("SELECT")
        || kw.eq_ignore_ascii_case("WITH")
        || kw.eq_ignore_ascii_case("VALUES")
        || kw.eq_ignore_ascii_case("TABLE")
}

fn leading_sql_keyword(sql: &str) -> Option<&str> {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if i < bytes.len() && bytes[i] == b'(' {
            i += 1;
            continue;
        }
        break;
    }
    let start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        i += 1;
    }
    (i > start).then(|| &sql[start..i])
}

fn row_matches_column_headers(row: &AthenaRow, col_specs: &[ColumnSpec]) -> bool {
    if col_specs.is_empty() || row.data.len() != col_specs.len() {
        return false;
    }
    row.data.iter().zip(col_specs.iter()).all(|(cell, col)| {
        let Some(val) = cell.var_char_value.as_deref() else {
            return false;
        };
        (!col.raw_label.is_empty() && val == col.raw_label)
            || (!col.raw_name.is_empty() && val == col.raw_name)
    })
}

fn compute_page_max_results(
    page_index: usize,
    expects_header: bool,
    limit: Option<usize>,
    collected: usize,
) -> usize {
    match limit {
        None => ATHENA_MAX_RESULTS,
        Some(lim) => {
            if page_index == 0 {
                let desired = if expects_header {
                    lim.saturating_add(1)
                } else {
                    lim
                };
                desired.clamp(1, ATHENA_MAX_RESULTS)
            } else {
                let remaining = lim.saturating_sub(collected);
                remaining.saturating_add(1).clamp(1, ATHENA_MAX_RESULTS)
            }
        }
    }
}

fn build_column_specs(raw_cols: Vec<AthenaColumnInfo>) -> Vec<ColumnSpec> {
    raw_cols
        .into_iter()
        .map(|c| {
            let raw_name = c.name.unwrap_or_default();
            let raw_label = c.label.unwrap_or_default();
            let display_name = clean_opt(Some(&raw_label))
                .or_else(|| clean_opt(Some(&raw_name)))
                .unwrap_or("")
                .to_string();
            let type_name = c.col_type.unwrap_or_default();
            let nullable = !c
                .nullable
                .as_deref()
                .is_some_and(|n| n.trim().eq_ignore_ascii_case("NOT_NULL"));
            ColumnSpec {
                info: ColumnInfo {
                    name: display_name,
                    data_type: type_name.clone(),
                    nullable,
                    ..Default::default()
                },
                raw_name,
                raw_label,
                type_name,
            }
        })
        .collect()
}

fn append_decoded_row(
    col_specs: &[ColumnSpec],
    raw_row: AthenaRow,
    limit: Option<usize>,
    out: &mut Vec<Vec<Value>>,
    truncated: &mut bool,
) -> bool {
    if let Some(lim) = limit
        && out.len() >= lim
    {
        *truncated = true;
        return false;
    }
    out.push(decode_athena_row(col_specs, raw_row));
    true
}

fn decode_athena_row(col_specs: &[ColumnSpec], raw_row: AthenaRow) -> Vec<Value> {
    raw_row
        .data
        .into_iter()
        .enumerate()
        .map(|(idx, datum)| {
            let type_name = col_specs.get(idx).map(|c| c.type_name.as_str()).unwrap_or("");
            decode_athena_cell(type_name, datum.var_char_value)
        })
        .collect()
}

fn normalize_athena_type(raw: &str) -> String {
    let trimmed = raw.trim();
    let head = trimmed.split(['(', '<']).next().unwrap_or(trimmed).trim();
    head.to_ascii_lowercase()
}

fn decode_athena_cell(type_name: &str, raw: Option<String>) -> Value {
    let Some(s) = raw else {
        return Value::Null;
    };
    match normalize_athena_type(type_name).as_str() {
        "tinyint" | "smallint" | "integer" | "int" | "bigint" => match s.trim().parse::<i64>() {
            Ok(i) => Value::Int(i),
            Err(_) => Value::Text(s),
        },
        "float" | "real" | "double" => match parse_athena_float(&s) {
            Some(f) => Value::Float(f),
            None => Value::Text(s),
        },
        "boolean" | "bool" => match s.trim().to_ascii_lowercase().as_str() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::Text(s),
        },
        "varbinary" | "binary" => match decode_athena_varbinary(&s) {
            Some(bytes) => Value::Bytes(bytes),
            None => Value::Text(s),
        },
        "json" => match serde_json::from_str::<serde_json::Value>(&s) {
            Ok(parsed) => Value::Json(parsed),
            Err(_) => Value::Text(s),
        },
        _ => Value::Text(s),
    }
}

fn parse_athena_float(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("nan") {
        return Some(f64::NAN);
    }
    if trimmed.eq_ignore_ascii_case("infinity")
        || trimmed.eq_ignore_ascii_case("+infinity")
        || trimmed.eq_ignore_ascii_case("inf")
        || trimmed.eq_ignore_ascii_case("+inf")
    {
        return Some(f64::INFINITY);
    }
    if trimmed.eq_ignore_ascii_case("-infinity") || trimmed.eq_ignore_ascii_case("-inf") {
        return Some(f64::NEG_INFINITY);
    }
    trimmed.parse::<f64>().ok()
}

/// Decodes Athena `varbinary` text values (commonly space-separated hex bytes like `"de ad be ef"`,
/// or continuous hex / `0x`-prefixed hex). Returns `None` if malformed so caller falls back to `Text`.
fn decode_athena_varbinary(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(Vec::new());
    }
    if trimmed.contains(char::is_whitespace) {
        let mut out = Vec::new();
        for tok in trimmed.split_whitespace() {
            if tok.len() != 2 {
                return None;
            }
            let b = u8::from_str_radix(tok, 16).ok()?;
            out.push(b);
        }
        return Some(out);
    }
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let pair = std::str::from_utf8(&bytes[i..i + 2]).ok()?;
        let b = u8::from_str_radix(pair, 16).ok()?;
        out.push(b);
        i += 2;
    }
    Some(out)
}

fn map_table_metadata(meta: AthenaTableMetadata) -> Option<ObjectSchema> {
    let name = meta
        .name
        .as_deref()
        .and_then(|n| clean_opt(Some(n)))?
        .to_string();
    let kind = map_athena_table_kind(meta.table_type.as_deref());

    let mut seen = HashSet::new();
    let mut columns = Vec::with_capacity(meta.columns.len() + meta.partition_keys.len());
    for col in meta.columns.into_iter().chain(meta.partition_keys) {
        let Some(col_name) = col.name.as_deref().and_then(|n| clean_opt(Some(n))) else {
            continue;
        };
        if !seen.insert(col_name.to_ascii_lowercase()) {
            continue;
        }
        columns.push(ColumnInfo {
            name: col_name.to_string(),
            data_type: col.col_type.unwrap_or_default(),
            nullable: true,
            is_primary_key: false,
            ..Default::default()
        });
    }

    Some(ObjectSchema {
        name,
        schema: None,
        kind,
        columns,
        indexes: Vec::new(),
        foreign_keys: Vec::new(),
    })
}

fn map_athena_table_kind(table_type: Option<&str>) -> String {
    let upper = table_type.unwrap_or("").trim().to_ascii_uppercase();
    if upper.contains("VIEW") {
        "view".into()
    } else {
        "table".into()
    }
}

// ============================================================================
// SQL Builders
// ============================================================================

fn split_athena_object(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim();
    if let Some((db, tbl)) = trimmed.split_once('.') {
        let d = db.trim().trim_matches('"');
        let t = tbl.trim().trim_matches('"');
        if !d.is_empty() && !t.is_empty() {
            return (Some(d), t);
        }
    }
    (None, trimmed.trim_matches('"'))
}

fn build_athena_select_sql(
    db: Option<&str>,
    table: &str,
    filter: Option<&str>,
    sort: &[SortSpec],
) -> String {
    let target = quote_qualified(EngineKind::Athena, db, table);
    let mut sql = format!("SELECT * FROM {target}");
    if let Some(f) = filter.and_then(|s| clean_opt(Some(s))) {
        let _ = write!(&mut sql, " WHERE ({f})");
    }
    if !sort.is_empty() {
        let keys: Vec<String> = sort
            .iter()
            .map(|s| {
                let dir = match s.direction {
                    SortDirection::Asc => "ASC",
                    SortDirection::Desc => "DESC",
                };
                format!("{} {dir}", quote_ident(EngineKind::Athena, &s.column))
            })
            .collect();
        let _ = write!(&mut sql, " ORDER BY {}", keys.join(", "));
    }
    sql
}

fn build_athena_page_sql(db: Option<&str>, table: &str, req: &PageRequest) -> String {
    let mut sql = build_athena_select_sql(db, table, req.filter.as_deref(), &req.sort);
    let fetch_limit = req.limit.saturating_add(1);
    if req.offset > 0 {
        let _ = write!(&mut sql, " OFFSET {} LIMIT {fetch_limit}", req.offset);
    } else {
        let _ = write!(&mut sql, " LIMIT {fetch_limit}");
    }
    sql
}

// ============================================================================
// Configuration Validation & Endpoint Resolution
// ============================================================================

fn extract_athena_options(cfg: &ConnectionConfig) -> Result<ExtractedAthenaOptions> {
    match cfg.engine_options.as_ref() {
        Some(EngineOptions::Athena {
            region,
            workgroup,
            s3_output_location,
            catalog,
            auth_mode,
            aws_profile,
        }) => {
            let clean_region = region.trim();
            validate_aws_region(clean_region)?;

            let clean_wg = clean_opt(Some(workgroup)).unwrap_or(DEFAULT_WORKGROUP);
            validate_no_control_chars("workgroup", clean_wg)?;

            let clean_cat = clean_opt(catalog.as_deref()).unwrap_or(DEFAULT_CATALOG);
            validate_no_control_chars("catalog", clean_cat)?;

            let clean_s3 = match clean_opt(Some(s3_output_location)) {
                Some(loc) => {
                    validate_s3_output_location(loc)?;
                    Some(loc.to_string())
                }
                None => None,
            };

            let clean_profile = match clean_opt(aws_profile.as_deref()) {
                Some(p) => {
                    validate_no_control_chars("aws_profile", p)?;
                    Some(p.to_string())
                }
                None => None,
            };

            Ok(ExtractedAthenaOptions {
                region: clean_region.to_string(),
                workgroup: clean_wg.to_string(),
                s3_output_location: clean_s3,
                catalog: clean_cat.to_string(),
                auth_mode: *auth_mode,
                aws_profile: clean_profile,
            })
        }
        Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::Redshift { .. }
            | EngineOptions::TrinoPresto { .. }
            | EngineOptions::Druid { .. }
            | EngineOptions::Pinot { .. }
            | EngineOptions::Snowflake { .. }
            | EngineOptions::BigQuery { .. }
            | EngineOptions::Databricks { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        ) => Err(MantaError::Connection(
            "AthenaDriver requires Athena engine options".into(),
        )),
        None => Err(MantaError::Connection(
            "Athena connection requires EngineOptions::Athena".into(),
        )),
    }
}

fn validate_no_control_chars(field: &str, value: &str) -> Result<()> {
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MantaError::Connection(format!(
            "Athena {field} cannot contain control characters"
        )));
    }
    Ok(())
}

fn validate_s3_output_location(loc: &str) -> Result<()> {
    validate_no_control_chars("s3_output_location", loc)?;
    let Some(rest) = loc.strip_prefix("s3://") else {
        return Err(MantaError::Connection(
            "Athena s3_output_location must start with `s3://` (or be left empty when managed by the WorkGroup)"
                .into(),
        ));
    };
    let bucket = rest.split('/').next().unwrap_or("");
    if bucket.is_empty() || bucket.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(MantaError::Connection(
            "Athena s3_output_location must include a valid S3 bucket name (`s3://<bucket>/...`)"
                .into(),
        ));
    }
    Ok(())
}

fn validate_query_execution_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > MAX_QUERY_EXECUTION_ID_LEN
        || id != id.trim()
        || id
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return Err(MantaError::Driver(
            "Athena returned an invalid QueryExecutionId".into(),
        ));
    }
    Ok(())
}

fn athena_endpoint_host(region: &str) -> Result<String> {
    let valid = validate_aws_region(region)?;
    let domain = if valid.starts_with("cn-") {
        "amazonaws.com.cn"
    } else {
        "amazonaws.com"
    };
    Ok(format!("athena.{valid}.{domain}"))
}

fn resolve_endpoint(
    cfg: &ConnectionConfig,
    region: &str,
    base_url_override: Option<&str>,
) -> Result<ResolvedEndpoint> {
    // Always validate region against SSRF even when an override is provided.
    let default_host = athena_endpoint_host(region)?;

    if let Some(ovr) = clean_opt(base_url_override) {
        let parsed = Url::parse(ovr)
            .map_err(|e| MantaError::Connection(format!("invalid Athena base URL: {e}")))?;
        let tls_enabled = match parsed.scheme() {
            "https" => true,
            "http" => {
                let h = parsed.host_str().unwrap_or("");
                if !is_loopback_host(h) {
                    return Err(MantaError::Connection(
                        "non-HTTPS Athena base URL override is restricted to loopback hosts".into(),
                    ));
                }
                false
            }
            _ => {
                return Err(MantaError::Connection(
                    "Athena base URL override must use http or https".into(),
                ));
            }
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(MantaError::Connection(
                "Athena base URL override cannot contain embedded credentials".into(),
            ));
        }
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| MantaError::Connection("Athena base URL override missing host".into()))?
            .to_string();
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if tls_enabled { DEFAULT_ATHENA_PORT } else { 80 });
        return Ok(ResolvedEndpoint {
            remote_host: host,
            remote_port: port,
            tls_enabled,
        });
    }

    if let Some(custom_host) = clean_opt(cfg.host.as_deref()) {
        if custom_host.bytes().any(|b| {
            b < 0x20
                || b == 0x7f
                || b.is_ascii_whitespace()
                || matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#')
        }) {
            return Err(MantaError::Connection(
                "Athena custom endpoint host contains invalid characters".into(),
            ));
        }
        let tls_enabled = cfg.tls.enabled;
        if !tls_enabled && !is_loopback_host(custom_host) {
            return Err(MantaError::Connection(
                "Athena non-loopback endpoint requires TLS".into(),
            ));
        }
        let port = cfg
            .port
            .unwrap_or(if tls_enabled { DEFAULT_ATHENA_PORT } else { 80 });
        return Ok(ResolvedEndpoint {
            remote_host: custom_host.to_string(),
            remote_port: port,
            tls_enabled,
        });
    }

    // Preserve TLS whenever connecting to the regional AWS Athena endpoint.
    Ok(ResolvedEndpoint {
        remote_host: default_host,
        remote_port: cfg.port.unwrap_or(DEFAULT_ATHENA_PORT),
        tls_enabled: true,
    })
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn clean_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn sanitize_snippet(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= MAX_ERROR_SNIPPET_CHARS {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(MAX_ERROR_SNIPPET_CHARS).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::{AwsAuthMode, EngineOptions, EnvTag};
    use manta_core::driver::{
        DriverRegistry, ReadBatch, ReadSource, RowErrorPolicy, RowImportPlan, RowMutation,
        SortDirection, SortSpec, SqlChunk, SqlStreamMsg, Value,
    };
    use ring::digest::{SHA256, digest};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Debug, Clone)]
    struct CapturedRpc {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: String,
        json: serde_json::Value,
    }

    async fn read_full_http_request(
        stream: &mut (impl AsyncReadExt + Unpin),
    ) -> Option<CapturedRpc> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };
        let header_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let mut lines = header_str.split("\r\n");
        let req_line = lines.next().unwrap_or("");
        let mut req_parts = req_line.split_whitespace();
        let method = req_parts.next().unwrap_or("").to_string();
        let path = req_parts.next().unwrap_or("").to_string();

        let mut headers = HashMap::new();
        let mut content_length = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let lk = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                if lk == "content-length" {
                    content_length = val.parse().unwrap_or(0);
                }
                headers.insert(lk, val);
            }
        }

        let body_start = header_end + 4;
        while buf.len() < body_start + content_length {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let body_bytes = &buf[body_start..(body_start + content_length).min(buf.len())];
        let body = String::from_utf8_lossy(body_bytes).into_owned();
        let json = serde_json::from_slice(body_bytes).unwrap_or(serde_json::Value::Null);

        Some(CapturedRpc {
            method,
            path,
            headers,
            body,
            json,
        })
    }

    async fn write_http_json(
        stream: &mut (impl AsyncWriteExt + Unpin),
        status: u16,
        reason: &str,
        body: &serde_json::Value,
    ) {
        let body_str = body.to_string();
        let resp = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/x-amz-json-1.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
            body_str.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
    }

    fn test_ssh() -> Arc<SshTunnelManager> {
        Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-athena-test-kh"),
        ))
    }

    fn base_athena_cfg(region: &str) -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("athena-test", EngineKind::Athena, EnvTag::Local);
        cfg.default_database = Some("analytics".into());
        cfg.engine_options = Some(EngineOptions::Athena {
            region: region.into(),
            workgroup: "analytics-wg".into(),
            s3_output_location: "s3://my-athena-bucket/results/".into(),
            catalog: Some("AwsDataCatalog".into()),
            auth_mode: AwsAuthMode::StaticKeys,
            aws_profile: None,
        });
        cfg
    }

    fn static_secrets(with_session_token: bool) -> ResolvedSecrets {
        ResolvedSecrets {
            aws_access_key_id: Some("AKIAIOSFODNN7EXAMPLE".into()),
            aws_secret_access_key: Some("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into()),
            aws_session_token: with_session_token.then(|| "FwoGZXIvYXdzEXAMPLETOKEN".into()),
            ..Default::default()
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let d = digest(&SHA256, bytes);
        let mut out = String::with_capacity(d.as_ref().len() * 2);
        for b in d.as_ref() {
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    #[tokio::test]
    async fn athena_signs_sigv4_strips_only_first_page_select_header_skips_count_and_stops_on_drop()
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::<CapturedRpc>::new()));
        let requests_srv = requests.clone();
        let select_poll_count = Arc::new(AtomicUsize::new(0));
        let select_poll_srv = select_poll_count.clone();
        let stopped_ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let stopped_srv = stopped_ids.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let reqs = requests_srv.clone();
                let polls = select_poll_srv.clone();
                let stopped = stopped_srv.clone();
                tokio::spawn(async move {
                    let Some(rpc) = read_full_http_request(&mut sock).await else {
                        return;
                    };
                    let target = rpc.headers.get("x-amz-target").cloned().unwrap_or_default();
                    let body = rpc.json.clone();
                    reqs.lock().unwrap().push(rpc);

                    match target.as_str() {
                        "AmazonAthena.ListDatabases" => {
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({
                                    "DatabaseList": [{ "Name": "analytics" }]
                                }),
                            )
                            .await;
                        }
                        "AmazonAthena.StartQueryExecution" => {
                            let sql = body["QueryString"].as_str().unwrap_or("");
                            let qid = if sql.starts_with("SHOW TABLES") {
                                "qid-show-1"
                            } else if sql.contains("OFFSET 5 LIMIT 3") {
                                "qid-page-1"
                            } else if sql.contains("slow_drop_table") {
                                "qid-drop-1"
                            } else if sql.contains("stream_drop_table") {
                                "qid-stream-drop-1"
                            } else if sql.contains("close_cancel_table") {
                                "qid-close-1"
                            } else if sql.contains("limit_check_table") {
                                "qid-limit-1"
                            } else {
                                "qid-select-1"
                            };
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({ "QueryExecutionId": qid }),
                            )
                            .await;
                        }
                        "AmazonAthena.GetQueryExecution" => {
                            let qid = body["QueryExecutionId"].as_str().unwrap_or("");
                            match qid {
                                "qid-select-1" => {
                                    let n = polls.fetch_add(1, Ordering::SeqCst);
                                    let state = match n {
                                        0 => "QUEUED",
                                        1 => "RUNNING",
                                        _ => "SUCCEEDED",
                                    };
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "QueryExecution": {
                                                "QueryExecutionId": qid,
                                                "StatementType": "DML",
                                                "Status": { "State": state }
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                "qid-show-1" => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "QueryExecution": {
                                                "QueryExecutionId": qid,
                                                "StatementType": "UTILITY",
                                                "Status": { "State": "SUCCEEDED" }
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                "qid-page-1" | "qid-limit-1" | "qid-stream-drop-1" => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "QueryExecution": {
                                                "QueryExecutionId": qid,
                                                "StatementType": "DML",
                                                "Status": { "State": "SUCCEEDED" }
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                "qid-drop-1" | "qid-close-1" => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "QueryExecution": {
                                                "QueryExecutionId": qid,
                                                "StatementType": "DML",
                                                "Status": { "State": "RUNNING" }
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                _ => {
                                    write_http_json(
                                        &mut sock,
                                        400,
                                        "Bad Request",
                                        &serde_json::json!({
                                            "__type": "InvalidRequestException",
                                            "Message": "unknown query id"
                                        }),
                                    )
                                    .await;
                                }
                            }
                        }
                        "AmazonAthena.GetQueryResults" => {
                            let qid = body["QueryExecutionId"].as_str().unwrap_or("");
                            let next_tok = body["NextToken"].as_str();
                            match (qid, next_tok) {
                                ("qid-select-1", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "NextToken": "page-2-token",
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "id", "Label": "id", "Type": "bigint", "Nullable": "NOT_NULL" },
                                                        { "Name": "name", "Label": "name", "Type": "varchar", "Nullable": "NULLABLE" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "id" }, { "VarCharValue": "name" }] },
                                                    { "Data": [{ "VarCharValue": "1" }, { "VarCharValue": "alice" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-select-1", Some("page-2-token")) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "id", "Label": "id", "Type": "bigint" },
                                                        { "Name": "name", "Label": "name", "Type": "varchar" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "2" }, { "VarCharValue": "bob" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-show-1", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "tab_name", "Label": "tab_name", "Type": "varchar" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "events" }] },
                                                    { "Data": [{ "VarCharValue": "users" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-page-1", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "id", "Label": "id", "Type": "bigint" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "id" }] },
                                                    { "Data": [{ "VarCharValue": "10" }] },
                                                    { "Data": [{ "VarCharValue": "9" }] },
                                                    { "Data": [{ "VarCharValue": "8" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-limit-1", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "NextToken": "more-rows",
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "id", "Label": "id", "Type": "bigint" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "id" }] },
                                                    { "Data": [{ "VarCharValue": "1" }] },
                                                    { "Data": [{ "VarCharValue": "2" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-stream-drop-1", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "NextToken": "stream-page-2",
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "id", "Label": "id", "Type": "bigint" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "id" }] },
                                                    { "Data": [{ "VarCharValue": "1" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                _ => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({ "ResultSet": { "Rows": [] } }),
                                    )
                                    .await;
                                }
                            }
                        }
                        "AmazonAthena.StopQueryExecution" => {
                            if let Some(id) = body["QueryExecutionId"].as_str() {
                                stopped.lock().unwrap().push(id.to_string());
                            }
                            write_http_json(&mut sock, 200, "OK", &serde_json::json!({})).await;
                        }
                        _ => {
                            write_http_json(
                                &mut sock,
                                400,
                                "Bad Request",
                                &serde_json::json!({ "__type": "UnknownOperationException" }),
                            )
                            .await;
                        }
                    }
                });
            }
        });

        let cfg = base_athena_cfg("us-east-1");
        let secrets = static_secrets(true);
        let base_url = format!("http://127.0.0.1:{port}");
        let drv = AthenaDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            ConnectOverrides {
                base_url: Some(&base_url),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // 1. Multi-page SELECT: strips header row ONLY on page 1, preserves row 0 on page 2.
        let res = drv
            .execute_read("analytics", "SELECT id, name FROM events", None)
            .await
            .unwrap();
        assert_eq!(res.columns.len(), 2);
        assert_eq!(res.columns[0].name, "id");
        assert!(!res.columns[0].nullable);
        assert_eq!(res.columns[1].name, "name");
        assert!(res.columns[1].nullable);
        assert_eq!(
            res.rows,
            vec![
                vec![Value::Int(1), Value::Text("alice".into())],
                vec![Value::Int(2), Value::Text("bob".into())],
            ]
        );
        assert!(!res.truncated);

        // 2. UTILITY query (SHOW TABLES): keeps row 0.
        let show_res = drv
            .execute_read("analytics", "SHOW TABLES", None)
            .await
            .unwrap();
        assert_eq!(
            show_res.rows,
            vec![
                vec![Value::Text("events".into())],
                vec![Value::Text("users".into())],
            ]
        );

        // 3. SELECT with limit = Some(2): page 1 requests MaxResults = 3 ((2 + 1).min(1000)).
        let lim_res = drv
            .execute_read("analytics", "SELECT id FROM limit_check_table", Some(2))
            .await
            .unwrap();
        assert_eq!(lim_res.rows.len(), 2);
        assert!(lim_res.truncated);

        // 4. fetch_page skips COUNT(*) and returns total_count: None + accurate truncated.
        let page = drv
            .fetch_page(
                "analytics",
                PageRequest {
                    object: "events".into(),
                    limit: 2,
                    offset: 5,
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
        assert_eq!(page.total_count, None);
        assert!(page.truncated);
        assert_eq!(page.rows, vec![vec![Value::Int(10)], vec![Value::Int(9)]]);

        // 5. Drop future mid-poll -> sends StopQueryExecution once.
        let drop_fut = drv.execute_read("analytics", "SELECT * FROM slow_drop_table", None);
        let timed = tokio::time::timeout(Duration::from_millis(250), drop_fut).await;
        assert!(timed.is_err(), "expected timeout so drop cancels query");
        tokio::time::sleep(Duration::from_millis(120)).await;

        // 6. Early stream receiver drop -> sends StopQueryExecution once.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<ReadBatch>(1);
        let stream_handle = tokio::spawn({
            let cfg2 = cfg.clone();
            let secrets2 = secrets.clone();
            let base_url2 = base_url.clone();
            async move {
                let d2 = AthenaDriver::connect_with_overrides(
                    &cfg2,
                    &secrets2,
                    test_ssh(),
                    ConnectOverrides {
                        base_url: Some(&base_url2),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                d2.stream_read(
                    "analytics",
                    ReadSource::Query("SELECT id FROM stream_drop_table".into()),
                    1,
                    tx,
                )
                .await
            }
        });
        let first_batch = rx.recv().await.unwrap();
        assert!(matches!(first_batch, ReadBatch::Columns(_)));
        drop(rx);
        let _ = stream_handle.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;

        // 7. close() cancels active query at most once even when future is also dropped.
        let drv = Arc::new(drv);
        let drv_q = drv.clone();
        let active_task = tokio::spawn(async move {
            let _ = drv_q
                .execute_read("analytics", "SELECT * FROM close_cancel_table", None)
                .await;
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        drv.close().await.unwrap();
        active_task.abort();
        let _ = active_task.await;
        tokio::time::sleep(Duration::from_millis(120)).await;

        // Verify SigV4 headers on EVERY captured request.
        let captured = requests.lock().unwrap().clone();
        assert!(!captured.is_empty());
        for rpc in &captured {
            assert_eq!(rpc.method, "POST");
            assert_eq!(rpc.path, "/");
            assert_eq!(
                rpc.headers.get("content-type").map(String::as_str),
                Some("application/x-amz-json-1.1")
            );
            assert!(
                rpc.headers
                    .get("x-amz-target")
                    .is_some_and(|t| t.starts_with("AmazonAthena.")),
                "missing X-Amz-Target header: {:?}",
                rpc.headers
            );
            let auth = rpc.headers.get("authorization").expect("Authorization header");
            assert!(
                auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/")
                    && auth.contains("/us-east-1/athena/aws4_request, SignedHeaders="),
                "unexpected SigV4 Authorization header: {auth}"
            );
            assert!(rpc.headers.contains_key("x-amz-date"));
            assert_eq!(
                rpc.headers.get("x-amz-content-sha256").map(String::as_str),
                Some(sha256_hex(rpc.body.as_bytes()).as_str())
            );
            assert_eq!(
                rpc.headers.get("x-amz-security-token").map(String::as_str),
                Some("FwoGZXIvYXdzEXAMPLETOKEN")
            );
        }

        // Verify StartQueryExecution never issued COUNT(*).
        let start_queries: Vec<&str> = captured
            .iter()
            .filter(|r| {
                r.headers.get("x-amz-target").map(String::as_str)
                    == Some("AmazonAthena.StartQueryExecution")
            })
            .filter_map(|r| r.json["QueryString"].as_str())
            .collect();
        assert!(
            !start_queries
                .iter()
                .any(|q| q.to_ascii_uppercase().contains("COUNT(*)")),
            "Athena fetch_page must never run SELECT COUNT(*): {start_queries:?}"
        );

        // Verify limit=Some(2) requested MaxResults = 3 on page 1.
        let limit_req = captured
            .iter()
            .find(|r| {
                r.headers.get("x-amz-target").map(String::as_str)
                    == Some("AmazonAthena.GetQueryResults")
                    && r.json["QueryExecutionId"].as_str() == Some("qid-limit-1")
            })
            .expect("limit GetQueryResults request");
        assert_eq!(limit_req.json["MaxResults"].as_u64(), Some(3));

        // Verify StopQueryExecution fired exactly once per cancelled query.
        let stops = stopped_ids.lock().unwrap().clone();
        assert_eq!(
            stops.iter().filter(|id| id.as_str() == "qid-drop-1").count(),
            1,
            "expected exactly 1 StopQueryExecution for drop cancel, got {stops:?}"
        );
        assert_eq!(
            stops
                .iter()
                .filter(|id| id.as_str() == "qid-stream-drop-1")
                .count(),
            1,
            "expected exactly 1 StopQueryExecution for stream receiver drop, got {stops:?}"
        );
        assert_eq!(
            stops.iter().filter(|id| id.as_str() == "qid-close-1").count(),
            1,
            "expected exactly 1 StopQueryExecution for close() cancel, got {stops:?}"
        );
        assert_eq!(drv.cancels_fired(), 2); // qid-drop-1 + qid-close-1 on drv

        srv.abort();
    }

    #[tokio::test]
    async fn athena_zero_scan_metadata_and_layer2_classifier_and_typed_values() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let targets = Arc::new(Mutex::new(Vec::<String>::new()));
        let targets_srv = targets.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let targets = targets_srv.clone();
                tokio::spawn(async move {
                    let Some(rpc) = read_full_http_request(&mut sock).await else {
                        return;
                    };
                    let target = rpc.headers.get("x-amz-target").cloned().unwrap_or_default();
                    let body = rpc.json.clone();
                    targets.lock().unwrap().push(target.clone());

                    match target.as_str() {
                        "AmazonAthena.ListDatabases" => {
                            if body["MaxResults"].as_u64() == Some(1) {
                                write_http_json(
                                    &mut sock,
                                    200,
                                    "OK",
                                    &serde_json::json!({ "DatabaseList": [{ "Name": "analytics" }] }),
                                )
                                .await;
                            } else if body.get("NextToken").is_none() {
                                write_http_json(
                                    &mut sock,
                                    200,
                                    "OK",
                                    &serde_json::json!({
                                        "DatabaseList": [{ "Name": "analytics" }, { "Name": "raw" }],
                                        "NextToken": "db-p2"
                                    }),
                                )
                                .await;
                            } else {
                                write_http_json(
                                    &mut sock,
                                    200,
                                    "OK",
                                    &serde_json::json!({
                                        "DatabaseList": [{ "Name": "curated" }]
                                    }),
                                )
                                .await;
                            }
                        }
                        "AmazonAthena.ListTableMetadata" => {
                            if body.get("NextToken").is_none() {
                                write_http_json(
                                    &mut sock,
                                    200,
                                    "OK",
                                    &serde_json::json!({
                                        "TableMetadataList": [{
                                            "Name": "events",
                                            "TableType": "EXTERNAL_TABLE",
                                            "Columns": [
                                                { "Name": "id", "Type": "bigint" },
                                                { "Name": "payload", "Type": "string" }
                                            ],
                                            "PartitionKeys": [
                                                { "Name": "dt", "Type": "date" }
                                            ]
                                        }],
                                        "NextToken": "tbl-p2"
                                    }),
                                )
                                .await;
                            } else {
                                write_http_json(
                                    &mut sock,
                                    200,
                                    "OK",
                                    &serde_json::json!({
                                        "TableMetadataList": [{
                                            "Name": "events_v",
                                            "TableType": "VIRTUAL_VIEW",
                                            "Columns": [{ "Name": "id", "Type": "bigint" }]
                                        }]
                                    }),
                                )
                                .await;
                            }
                        }
                        "AmazonAthena.GetTableMetadata" => {
                            if body["TableName"].as_str() == Some("events") {
                                write_http_json(
                                    &mut sock,
                                    200,
                                    "OK",
                                    &serde_json::json!({
                                        "TableMetadata": {
                                            "Name": "events",
                                            "TableType": "EXTERNAL_TABLE",
                                            "Columns": [{ "Name": "id", "Type": "bigint" }],
                                            "PartitionKeys": [{ "Name": "dt", "Type": "date" }]
                                        }
                                    }),
                                )
                                .await;
                            } else {
                                write_http_json(
                                    &mut sock,
                                    400,
                                    "Bad Request",
                                    &serde_json::json!({
                                        "__type": "MetadataException",
                                        "Message": "Table not found"
                                    }),
                                )
                                .await;
                            }
                        }
                        "AmazonAthena.StartQueryExecution" => {
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({ "QueryExecutionId": "qid-types" }),
                            )
                            .await;
                        }
                        "AmazonAthena.GetQueryExecution" => {
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({
                                    "QueryExecution": {
                                        "QueryExecutionId": "qid-types",
                                        "StatementType": "DML",
                                        "Status": { "State": "SUCCEEDED" }
                                    }
                                }),
                            )
                            .await;
                        }
                        "AmazonAthena.GetQueryResults" => {
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({
                                    "ResultSet": {
                                        "ResultSetMetadata": {
                                            "ColumnInfo": [
                                                { "Name": "i", "Label": "i", "Type": "bigint" },
                                                { "Name": "f", "Label": "f", "Type": "double" },
                                                { "Name": "b", "Label": "b", "Type": "boolean" },
                                                { "Name": "bin", "Label": "bin", "Type": "varbinary" },
                                                { "Name": "j", "Label": "j", "Type": "json" },
                                                { "Name": "n", "Label": "n", "Type": "varchar" }
                                            ]
                                        },
                                        "Rows": [
                                            { "Data": [
                                                { "VarCharValue": "i" },
                                                { "VarCharValue": "f" },
                                                { "VarCharValue": "b" },
                                                { "VarCharValue": "bin" },
                                                { "VarCharValue": "j" },
                                                { "VarCharValue": "n" }
                                            ]},
                                            { "Data": [
                                                { "VarCharValue": "42" },
                                                { "VarCharValue": "3.5" },
                                                { "VarCharValue": "true" },
                                                { "VarCharValue": "de ad be ef" },
                                                { "VarCharValue": "{\"ok\":1}" },
                                                {}
                                            ]}
                                        ]
                                    }
                                }),
                            )
                            .await;
                        }
                        _ => {
                            write_http_json(
                                &mut sock,
                                400,
                                "Bad Request",
                                &serde_json::json!({ "__type": "UnknownOperationException" }),
                            )
                            .await;
                        }
                    }
                });
            }
        });

        let cfg = base_athena_cfg("us-east-1");
        let secrets = static_secrets(true);
        let base_url = format!("http://127.0.0.1:{port}");
        let drv = AthenaDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            ConnectOverrides {
                base_url: Some(&base_url),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Debug redaction check
        let dbg = format!("{drv:?}");
        assert!(!dbg.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!dbg.contains("wJalrXUtnFEMI"));
        assert!(!dbg.contains("FwoGZXIvYXdzEXAMPLETOKEN"));

        // Zero-scan list_databases & get_schema
        let dbs = drv.list_databases().await.unwrap();
        assert_eq!(dbs, vec!["analytics", "raw", "curated"]);

        let schema = drv.get_schema("analytics", None).await.unwrap();
        assert_eq!(schema.database, "analytics");
        assert_eq!(schema.objects.len(), 2);
        assert_eq!(schema.objects[0].name, "events");
        assert_eq!(schema.objects[0].kind, "table");
        assert_eq!(schema.objects[0].schema, None);
        assert_eq!(schema.objects[0].columns.len(), 3);
        assert_eq!(schema.objects[0].columns[2].name, "dt");
        assert!(!schema.objects[0].columns[2].is_primary_key);
        assert!(schema.objects[0].columns[2].nullable);
        assert_eq!(schema.objects[1].name, "events_v");
        assert_eq!(schema.objects[1].kind, "view");

        // Filtered get_schema via GetTableMetadata + missing table error
        let one = drv.get_schema("analytics", Some("events")).await.unwrap();
        assert_eq!(one.objects.len(), 1);
        assert_eq!(one.objects[0].columns.len(), 2);
        let missing_err = drv
            .get_schema("analytics", Some("missing_tbl"))
            .await
            .unwrap_err();
        assert!(matches!(missing_err, MantaError::Driver(_)));

        // Ensure zero StartQueryExecution calls occurred during ping/list_databases/get_schema
        assert!(
            !targets
                .lock()
                .unwrap()
                .iter()
                .any(|t| t == "AmazonAthena.StartQueryExecution")
        );

        // Layer 2 QueryClassifier blocks dangerous / multi-statement queries BEFORE HTTP
        for bad_sql in [
            "UNLOAD (SELECT * FROM events) TO 's3://b/out/'",
            "MSCK REPAIR TABLE events",
            "DROP TABLE events",
            "CALL system.register_partition('analytics', 'events')",
            "SELECT 1; SELECT 2",
        ] {
            let err = drv
                .execute_read("analytics", bad_sql, None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, MantaError::QueryRejected(_)),
                "expected QueryRejected for `{bad_sql}`, got {err:?}"
            );
        }
        let page_bad = drv
            .fetch_page(
                "analytics",
                PageRequest {
                    object: "events".into(),
                    limit: 10,
                    offset: 0,
                    sort: Vec::new(),
                    filter: Some("1=1; DROP TABLE events".into()),
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(page_bad, MantaError::QueryRejected(_)));
        assert!(
            !targets
                .lock()
                .unwrap()
                .iter()
                .any(|t| t == "AmazonAthena.StartQueryExecution"),
            "rejected queries must never hit StartQueryExecution"
        );

        // Typed value decoding
        let typed = drv
            .execute_read("analytics", "SELECT i, f, b, bin, j, n FROM types", None)
            .await
            .unwrap();
        assert_eq!(
            typed.rows,
            vec![vec![
                Value::Int(42),
                Value::Float(3.5),
                Value::Bool(true),
                Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef]),
                Value::Json(serde_json::json!({"ok": 1})),
                Value::Null,
            ]]
        );

        // Capabilities & unsupported OLTP operations
        let caps = drv.capabilities();
        assert_eq!(caps.data_model, DataModel::Tabular);
        assert!(!caps.supports_schemas);
        assert!(!caps.supports_transactions);
        assert!(caps.supports_explain);
        assert!(caps.supports_cancel);
        assert!(!caps.supports_inline_edit);
        assert!(caps.supports_pagination);
        assert!(matches!(
            drv.apply_edits("analytics", "events", &[]).await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            drv.apply_mutations("analytics", "events", &[] as &[RowMutation])
                .await,
            Err(MantaError::Unsupported(_))
        ));
        let (_imp_tx, imp_rx) = tokio::sync::mpsc::channel(1);
        let (prog_tx, _prog_rx) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            drv.import_rows(
                "analytics",
                RowImportPlan {
                    target_table: "events".into(),
                    columns: vec!["id".into()],
                    create_table_sql: None,
                    single_transaction: false,
                    on_error: RowErrorPolicy::StopKeep,
                },
                imp_rx,
                prog_tx,
            )
            .await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            drv.execute_script("analytics", &["SELECT 1".into()], true, None)
                .await,
            Err(MantaError::Unsupported(_))
        ));
        let (sql_tx, sql_rx) = tokio::sync::mpsc::channel(1);
        let (sp_tx, _sp_rx) = tokio::sync::mpsc::channel(1);
        let _ = sql_tx
            .send(SqlStreamMsg::Statement(SqlChunk {
                index: 1,
                line: 1,
                sql: "SELECT 1".into(),
            }))
            .await;
        assert!(matches!(
            drv.import_sql("analytics", true, false, sql_rx, sp_tx).await,
            Err(MantaError::Unsupported(_))
        ));

        // DriverRegistry registration & connect check via loopback cfg.host
        let mut reg = DriverRegistry::new();
        crate::register_builtin_drivers(&mut reg, test_ssh());
        assert!(reg.supports(EngineKind::Athena));
        let mut reg_cfg = base_athena_cfg("us-east-1");
        reg_cfg.host = Some("127.0.0.1".into());
        reg_cfg.port = Some(port);
        reg_cfg.tls.enabled = false;
        let reg_drv = reg.connect(reg_cfg, secrets).await.unwrap();
        assert_eq!(reg_drv.engine(), EngineKind::Athena);

        srv.abort();
    }

    #[tokio::test]
    async fn athena_omitted_statement_type_header_strip_and_ddl_writes_and_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured_starts = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let starts_srv = captured_starts.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let starts = starts_srv.clone();
                tokio::spawn(async move {
                    let Some(rpc) = read_full_http_request(&mut sock).await else {
                        return;
                    };
                    let target = rpc.headers.get("x-amz-target").cloned().unwrap_or_default();
                    let body = rpc.json.clone();
                    match target.as_str() {
                        "AmazonAthena.ListDatabases" => {
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({ "DatabaseList": [] }),
                            )
                            .await;
                        }
                        "AmazonAthena.StartQueryExecution" => {
                            starts.lock().unwrap().push(body.clone());
                            let sql = body["QueryString"].as_str().unwrap_or("");
                            let qid = if sql.starts_with("WITH ") {
                                "qid-no-stmt-type-select"
                            } else if sql.starts_with("DESCRIBE ") {
                                "qid-no-stmt-type-desc"
                            } else if sql.contains("fail_table") {
                                "qid-failed"
                            } else if sql.contains("cancel_table") {
                                "qid-cancelled"
                            } else {
                                "qid-ddl"
                            };
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({ "QueryExecutionId": qid }),
                            )
                            .await;
                        }
                        "AmazonAthena.GetQueryExecution" => {
                            let qid = body["QueryExecutionId"].as_str().unwrap_or("");
                            match qid {
                                "qid-no-stmt-type-select" | "qid-no-stmt-type-desc" => {
                                    // Deliberately omit StatementType
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "QueryExecution": {
                                                "QueryExecutionId": qid,
                                                "Status": { "State": "SUCCEEDED" }
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                "qid-failed" => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "QueryExecution": {
                                                "QueryExecutionId": qid,
                                                "Status": {
                                                    "State": "FAILED",
                                                    "StateChangeReason": "SYNTAX_ERROR: line 1:15: Table does not exist"
                                                }
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                "qid-cancelled" => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "QueryExecution": {
                                                "QueryExecutionId": qid,
                                                "Status": { "State": "CANCELLED" }
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                "qid-ddl" => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "QueryExecution": {
                                                "QueryExecutionId": qid,
                                                "StatementType": "DDL",
                                                "Status": { "State": "SUCCEEDED" }
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                _ => {}
                            }
                        }
                        "AmazonAthena.GetQueryResults" => {
                            let qid = body["QueryExecutionId"].as_str().unwrap_or("");
                            match qid {
                                "qid-no-stmt-type-select" => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "c1", "Label": "alias_1", "Type": "bigint" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "alias_1" }] },
                                                    { "Data": [{ "VarCharValue": "99" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                "qid-no-stmt-type-desc" => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "col_name", "Label": "col_name", "Type": "varchar" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "id\tbigint" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                "qid-ddl" => {
                                    write_http_json(
                                        &mut sock,
                                        400,
                                        "Bad Request",
                                        &serde_json::json!({
                                            "__type": "com.amazonaws.athena#InvalidRequestException",
                                            "Message": "Query did not return results"
                                        }),
                                    )
                                    .await;
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                });
            }
        });

        // WorkGroup-managed output location (empty s3_output_location omits ResultConfiguration)
        let mut cfg = base_athena_cfg("us-west-2");
        cfg.engine_options = Some(EngineOptions::Athena {
            region: "us-west-2".into(),
            workgroup: "".into(),
            s3_output_location: "".into(),
            catalog: None,
            auth_mode: AwsAuthMode::StaticKeys,
            aws_profile: None,
        });
        let base_url = format!("http://127.0.0.1:{port}");
        let drv = AthenaDriver::connect_with_overrides(
            &cfg,
            &static_secrets(false),
            test_ssh(),
            ConnectOverrides {
                base_url: Some(&base_url),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Omitted StatementType + WITH query matching header -> strips row 0
        let cte = drv
            .execute_read("analytics", "WITH t AS (SELECT 99 AS alias_1) SELECT alias_1 FROM t", None)
            .await
            .unwrap();
        assert_eq!(cte.rows, vec![vec![Value::Int(99)]]);

        // Omitted StatementType + DESCRIBE -> keeps row 0
        let desc = drv
            .execute_read("analytics", "DESCRIBE events", None)
            .await
            .unwrap();
        assert_eq!(desc.rows, vec![vec![Value::Text("id\tbigint".into())]]);

        // FAILED query surfaces StateChangeReason as MantaError::Driver
        let fail_err = drv
            .execute_read("analytics", "SELECT * FROM fail_table", None)
            .await
            .unwrap_err();
        match fail_err {
            MantaError::Driver(msg) => assert!(msg.contains("SYNTAX_ERROR"), "got: {msg}"),
            other => panic!("expected Driver error, got {other:?}"),
        }

        // CANCELLED query returns MantaError::Cancelled
        let cancel_err = drv
            .execute_read("analytics", "SELECT * FROM cancel_table", None)
            .await
            .unwrap_err();
        assert!(matches!(cancel_err, MantaError::Cancelled));

        // DDL write succeeds cleanly even when GetQueryResults returns no-results error
        let ddl = drv
            .execute_write("analytics", "DROP TABLE IF EXISTS old_events")
            .await
            .unwrap();
        assert!(ddl.rows.is_empty());

        // Verify blank workgroup -> "primary", blank catalog -> "AwsDataCatalog", empty s3 -> omitted ResultConfiguration
        let starts = captured_starts.lock().unwrap();
        let first_start = &starts[0];
        assert_eq!(first_start["WorkGroup"], "primary");
        assert_eq!(first_start["QueryExecutionContext"]["Catalog"], "AwsDataCatalog");
        assert!(first_start.get("ResultConfiguration").is_none());

        srv.abort();
    }

    #[tokio::test]
    async fn athena_auth_error_mapping_and_expired_token_single_retry() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let auth_headers = Arc::new(Mutex::new(Vec::<String>::new()));
        let auth_srv = auth_headers.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let auth_seen = auth_srv.clone();
                let calls = calls_srv.clone();
                tokio::spawn(async move {
                    let Some(rpc) = read_full_http_request(&mut sock).await else {
                        return;
                    };
                    let auth = rpc.headers.get("authorization").cloned().unwrap_or_default();
                    auth_seen.lock().unwrap().push(auth.clone());
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        // Initial ping succeeds
                        write_http_json(
                            &mut sock,
                            200,
                            "OK",
                            &serde_json::json!({ "DatabaseList": [{ "Name": "analytics" }] }),
                        )
                        .await;
                    } else if n == 1 {
                        // First list_databases fails with ExpiredTokenException
                        write_http_json(
                            &mut sock,
                            400,
                            "Bad Request",
                            &serde_json::json!({
                                "__type": "com.amazonaws.athena#ExpiredTokenException",
                                "message": "The security token included in the request is expired"
                            }),
                        )
                        .await;
                    } else if auth.contains("AKIAFRESHKEYEXAMPLE1") {
                        // Retried with refreshed creds -> succeeds!
                        write_http_json(
                            &mut sock,
                            200,
                            "OK",
                            &serde_json::json!({ "DatabaseList": [{ "Name": "refreshed_db" }] }),
                        )
                        .await;
                    } else {
                        write_http_json(
                            &mut sock,
                            403,
                            "Forbidden",
                            &serde_json::json!({
                                "__type": "AccessDeniedException",
                                "Message": "User is not authorized"
                            }),
                        )
                        .await;
                    }
                });
            }
        });

        let cfg = base_athena_cfg("us-east-1");
        let base_url = format!("http://127.0.0.1:{port}");
        let refresh_count = Arc::new(AtomicUsize::new(0));
        let rc = refresh_count.clone();
        let drv = AthenaDriver::connect_with_overrides(
            &cfg,
            &static_secrets(true),
            test_ssh(),
            ConnectOverrides {
                base_url: Some(&base_url),
                cred_refresher: Some(Arc::new(move || {
                    rc.fetch_add(1, Ordering::SeqCst);
                    Ok(AwsCredentials {
                        access_key_id: "AKIAFRESHKEYEXAMPLE1".into(),
                        secret_access_key: "freshSecretAccessKeyExample1234567890".into(),
                        session_token: Some("freshSessionToken".into()),
                    })
                })),
            },
        )
        .await
        .unwrap();

        let dbs = drv.list_databases().await.unwrap();
        assert_eq!(dbs, vec!["refreshed_db"]);
        assert_eq!(refresh_count.load(Ordering::SeqCst), 1);

        // StaticKeys without refresher receiving 403 AccessDeniedException -> MantaError::Auth
        let err = AthenaDriver::connect_with_overrides(
            &cfg,
            &static_secrets(false),
            test_ssh(),
            ConnectOverrides {
                base_url: Some(&base_url),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, MantaError::Auth(_)), "expected Auth, got {err:?}");

        srv.abort();
    }

    #[test]
    fn athena_validation_endpoints_and_decoder_edge_cases() {
        // Region SSRF validation
        for bad in [
            "",
            "us-east-1.evil.com",
            "us-east-1/foo",
            "us-east-1@evil",
            "US-EAST-1",
            "invalid",
        ] {
            assert!(
                athena_endpoint_host(bad).is_err(),
                "expected invalid region `{bad}` to fail"
            );
        }

        // Standard and China partition endpoints preserve TLS when cfg.host is None
        let mut cfg = base_athena_cfg("us-east-1");
        cfg.tls.enabled = false;
        let ep_std = resolve_endpoint(&cfg, "us-east-1", None).unwrap();
        assert_eq!(ep_std.remote_host, "athena.us-east-1.amazonaws.com");
        assert_eq!(ep_std.remote_port, 443);
        assert!(ep_std.tls_enabled);

        let ep_cn = resolve_endpoint(&cfg, "cn-north-1", None).unwrap();
        assert_eq!(ep_cn.remote_host, "athena.cn-north-1.amazonaws.com.cn");
        assert_eq!(ep_cn.remote_port, 443);
        assert!(ep_cn.tls_enabled);

        // S3 output location validation
        assert!(validate_s3_output_location("s3://bucket/prefix/").is_ok());
        assert!(validate_s3_output_location("s3://bucket").is_ok());
        assert!(validate_s3_output_location("http://bucket/prefix").is_err());
        assert!(validate_s3_output_location("s3://").is_err());
        assert!(validate_s3_output_location("s3:///no-bucket").is_err());
        assert!(validate_s3_output_location("s3://bucket/\r\ninjected").is_err());

        // Pagination SQL validates through QueryClassifier for both offset == 0 and offset > 0
        let sql0 = build_athena_page_sql(
            Some("analytics"),
            "events",
            &PageRequest {
                object: "events".into(),
                limit: 50,
                offset: 0,
                sort: Vec::new(),
                filter: None,
                include_row_id: false,
                ..Default::default()
            },
        );
        assert_eq!(sql0, "SELECT * FROM \"analytics\".\"events\" LIMIT 51");
        assert!(AthenaDriver::validate_read_query(&sql0).is_ok());

        let sql_off = build_athena_page_sql(
            Some("analytics"),
            "events",
            &PageRequest {
                object: "events".into(),
                limit: 50,
                offset: 100,
                sort: vec![SortSpec {
                    column: "id".into(),
                    direction: SortDirection::Asc,
                }],
                filter: Some("status = 'ok'".into()),
                include_row_id: false,
                ..Default::default()
            },
        );
        assert_eq!(
            sql_off,
            "SELECT * FROM \"analytics\".\"events\" WHERE (status = 'ok') ORDER BY \"id\" ASC OFFSET 100 LIMIT 51"
        );
        assert!(AthenaDriver::validate_read_query(&sql_off).is_ok());

        // Typed value decoding edge cases
        assert_eq!(
            decode_athena_cell("bigint", Some("99999999999999999999999".into())),
            Value::Text("99999999999999999999999".into())
        );
        match decode_athena_cell("double", Some("NaN".into())) {
            Value::Float(f) => assert!(f.is_nan()),
            other => panic!("expected NaN float, got {other:?}"),
        }
        assert_eq!(
            decode_athena_cell("double", Some("Infinity".into())),
            Value::Float(f64::INFINITY)
        );
        assert_eq!(
            decode_athena_cell("double", Some("-Infinity".into())),
            Value::Float(f64::NEG_INFINITY)
        );
        assert_eq!(
            decode_athena_cell("varbinary", Some("".into())),
            Value::Bytes(Vec::new())
        );
        assert_eq!(
            decode_athena_cell("varbinary", Some("not-hex!".into())),
            Value::Text("not-hex!".into())
        );
        assert_eq!(
            decode_athena_cell("json", Some("{invalid".into())),
            Value::Text("{invalid".into())
        );
        assert_eq!(
            decode_athena_cell("decimal(10, 2)", Some("123.45".into())),
            Value::Text("123.45".into())
        );
        assert_eq!(
            decode_athena_cell("timestamp with time zone", Some("2026-01-01 00:00:00 UTC".into())),
            Value::Text("2026-01-01 00:00:00 UTC".into())
        );

        // EngineOptions mismatch / None rejected cleanly
        let mut wrong_opts = base_athena_cfg("us-east-1");
        wrong_opts.engine_options = None;
        assert!(matches!(
            extract_athena_options(&wrong_opts),
            Err(MantaError::Connection(_))
        ));
        wrong_opts.engine_options = Some(EngineOptions::ClickHouse { native_port: None });
        assert!(matches!(
            extract_athena_options(&wrong_opts),
            Err(MantaError::Connection(_))
        ));
    }

    #[tokio::test]
    async fn athena_stream_object_scripts_import_sql_view_def_and_auth_validation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let Some(rpc) = read_full_http_request(&mut sock).await else {
                        return;
                    };
                    let target = rpc.headers.get("x-amz-target").cloned().unwrap_or_default();
                    let body = rpc.json.clone();
                    match target.as_str() {
                        "AmazonAthena.ListDatabases" => {
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({ "DatabaseList": [{ "Name": "analytics" }] }),
                            )
                            .await;
                        }
                        "AmazonAthena.GetTableMetadata" => {
                            // Exercise UnknownOperationException fallback to ListTableMetadata
                            write_http_json(
                                &mut sock,
                                400,
                                "Bad Request",
                                &serde_json::json!({ "__type": "UnknownOperationException" }),
                            )
                            .await;
                        }
                        "AmazonAthena.ListTableMetadata" => {
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({
                                    "TableMetadataList": [{
                                        "Name": "orders",
                                        "TableType": "EXTERNAL_TABLE",
                                        "Columns": [{ "Name": "order_id", "Type": "bigint" }]
                                    }]
                                }),
                            )
                            .await;
                        }
                        "AmazonAthena.StartQueryExecution" => {
                            let sql = body["QueryString"].as_str().unwrap_or("");
                            let qid = if sql.starts_with("SHOW CREATE VIEW") {
                                "qid-view"
                            } else if sql.starts_with("CREATE TABLE") {
                                "qid-create"
                            } else if sql.starts_with("INSERT INTO") {
                                "qid-insert"
                            } else {
                                "qid-stream-obj"
                            };
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({ "QueryExecutionId": qid }),
                            )
                            .await;
                        }
                        "AmazonAthena.GetQueryExecution" => {
                            let qid = body["QueryExecutionId"].as_str().unwrap_or("");
                            let stmt_type = match qid {
                                "qid-view" => "UTILITY",
                                "qid-create" => "DDL",
                                _ => "DML",
                            };
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({
                                    "QueryExecution": {
                                        "QueryExecutionId": qid,
                                        "StatementType": stmt_type,
                                        "Status": { "State": "SUCCEEDED" }
                                    }
                                }),
                            )
                            .await;
                        }
                        "AmazonAthena.GetQueryResults" => {
                            let qid = body["QueryExecutionId"].as_str().unwrap_or("");
                            let next = body["NextToken"].as_str();
                            match (qid, next) {
                                ("qid-stream-obj", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "NextToken": "obj-p2",
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "order_id", "Label": "order_id", "Type": "bigint" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "order_id" }] },
                                                    { "Data": [{ "VarCharValue": "100" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-stream-obj", Some("obj-p2")) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "order_id", "Label": "order_id", "Type": "bigint" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "200" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-view", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "createtab_stmt", "Type": "varchar" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "CREATE VIEW analytics.v_orders AS" }] },
                                                    { "Data": [{ "VarCharValue": "SELECT order_id FROM analytics.orders" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-create", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({ "ResultSet": { "Rows": [] } }),
                                    )
                                    .await;
                                }
                                ("qid-insert", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "UpdateCount": 3,
                                            "ResultSet": { "Rows": [] }
                                        }),
                                    )
                                    .await;
                                }
                                _ => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({ "ResultSet": { "Rows": [] } }),
                                    )
                                    .await;
                                }
                            }
                        }
                        _ => {}
                    }
                });
            }
        });

        let cfg = base_athena_cfg("us-east-1");
        let base_url = format!("http://127.0.0.1:{port}");
        let drv = AthenaDriver::connect_with_overrides(
            &cfg,
            &static_secrets(false),
            test_ssh(),
            ConnectOverrides {
                base_url: Some(&base_url),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Fallback from GetTableMetadata UnknownOperationException -> ListTableMetadata filter
        let found = drv.get_schema("analytics", Some("orders")).await.unwrap();
        assert_eq!(found.objects.len(), 1);
        assert_eq!(found.objects[0].name, "orders");

        // stream_read with ReadSource::Object across 2 pages (header stripped on page 1 only)
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let sent = drv
            .stream_read(
                "analytics",
                ReadSource::Object {
                    object: "orders".into(),
                    filter: Some("order_id >= 100".into()),
                    sort: vec![SortSpec {
                        column: "order_id".into(),
                        direction: SortDirection::Asc,
                    }],
                },
                10,
                tx,
            )
            .await
            .unwrap();
        assert_eq!(sent, 2);
        let mut streamed_rows = Vec::new();
        while let Some(batch) = rx.recv().await {
            if let ReadBatch::Rows(rows) = batch {
                streamed_rows.extend(rows);
            }
        }
        assert_eq!(
            streamed_rows,
            vec![vec![Value::Int(100)], vec![Value::Int(200)]]
        );

        // stream_read rejects malicious filter BEFORE HTTP
        let (bad_tx, _bad_rx) = tokio::sync::mpsc::channel(1);
        let bad_stream = drv
            .stream_read(
                "analytics",
                ReadSource::Object {
                    object: "orders".into(),
                    filter: Some("1=1; DROP TABLE orders".into()),
                    sort: Vec::new(),
                },
                10,
                bad_tx,
            )
            .await
            .unwrap_err();
        assert!(matches!(bad_stream, MantaError::QueryRejected(_)));

        // view_definition
        let vd = drv
            .view_definition("analytics", None, "v_orders")
            .await
            .unwrap()
            .unwrap();
        assert!(vd.contains("CREATE VIEW analytics.v_orders AS"));

        // execute_script (wrap_tx = false)
        let script = drv
            .execute_script(
                "analytics",
                &[
                    "CREATE TABLE t (id bigint)".into(),
                    "INSERT INTO t VALUES (1), (2), (3)".into(),
                    "SELECT order_id FROM orders".into(),
                ],
                false,
                None,
            )
            .await
            .unwrap();
        assert_eq!(script.statements_executed, 3);
        assert_eq!(script.total_rows_affected, 3);
        assert_eq!(
            script.last_result.as_ref().unwrap().rows,
            vec![vec![Value::Int(100)], vec![Value::Int(200)]]
        );

        // import_sql (single_transaction = false)
        let (sql_tx, sql_rx) = tokio::sync::mpsc::channel(4);
        let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel(4);
        sql_tx
            .send(SqlStreamMsg::Statement(SqlChunk {
                index: 1,
                line: 1,
                sql: "CREATE TABLE t (id bigint)".into(),
            }))
            .await
            .unwrap();
        sql_tx
            .send(SqlStreamMsg::Statement(SqlChunk {
                index: 2,
                line: 2,
                sql: "INSERT INTO t VALUES (1)".into(),
            }))
            .await
            .unwrap();
        sql_tx.send(SqlStreamMsg::Finish).await.unwrap();
        let outcome = drv
            .import_sql("analytics", false, false, sql_rx, prog_tx)
            .await
            .unwrap();
        assert_eq!(outcome.executed, 2);
        assert_eq!(outcome.failed_count, 0);
        assert!(!outcome.rolled_back);
        assert!(outcome.fatal_error.is_none());
        let mut progress_count = 0;
        while let Some(p) = prog_rx.recv().await {
            progress_count += p.executed;
        }
        assert_eq!(progress_count, 2);

        // Auth validation checks: StaticKeys missing secrets & invalid profile CLI args
        let missing_keys_err = AthenaDriver::connect_with_overrides(
            &cfg,
            &ResolvedSecrets::default(),
            test_ssh(),
            ConnectOverrides {
                base_url: Some(&base_url),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(missing_keys_err, MantaError::Auth(_)));

        let mut bad_prof_cfg = base_athena_cfg("us-east-1");
        bad_prof_cfg.engine_options = Some(EngineOptions::Athena {
            region: "us-east-1".into(),
            workgroup: "primary".into(),
            s3_output_location: "s3://bucket/out/".into(),
            catalog: None,
            auth_mode: AwsAuthMode::CliSso,
            aws_profile: Some("--bad-flag".into()),
        });
        let bad_prof_err = AthenaDriver::connect_with_overrides(
            &bad_prof_cfg,
            &ResolvedSecrets::default(),
            test_ssh(),
            ConnectOverrides {
                base_url: Some(&base_url),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(bad_prof_err, MantaError::Auth(_)));

        srv.abort();
    }

    #[tokio::test]
    async fn athena_poll_error_stops_query_and_edge_cases() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let stopped_ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let stopped_srv = stopped_ids.clone();
        let max_results_seen = Arc::new(Mutex::new(HashMap::<String, u64>::new()));
        let max_results_srv = max_results_seen.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let stopped = stopped_srv.clone();
                let max_res = max_results_srv.clone();
                tokio::spawn(async move {
                    let Some(rpc) = read_full_http_request(&mut sock).await else {
                        return;
                    };
                    let target = rpc.headers.get("x-amz-target").cloned().unwrap_or_default();
                    let body = rpc.json.clone();

                    match target.as_str() {
                        "AmazonAthena.ListDatabases" => {
                            if body["MaxResults"].as_u64() == Some(1) {
                                write_http_json(
                                    &mut sock,
                                    200,
                                    "OK",
                                    &serde_json::json!({ "DatabaseList": [{ "Name": "analytics" }] }),
                                )
                                .await;
                            } else {
                                write_http_json(
                                    &mut sock,
                                    403,
                                    "Forbidden",
                                    &serde_json::json!({
                                        "__type": "AccessDeniedException",
                                        "Message": "IAM policy denies ListDatabases"
                                    }),
                                )
                                .await;
                            }
                        }
                        "AmazonAthena.StartQueryExecution" => {
                            let sql = body["QueryString"].as_str().unwrap_or("");
                            let qid = if sql.contains("poll_500_table") {
                                "qid-poll-500"
                            } else if sql.contains("unfinished_table") {
                                "qid-unfinished"
                            } else if sql.contains("limit_zero_more") {
                                "qid-lim0-more"
                            } else if sql.contains("limit_zero_empty") {
                                "qid-lim0-empty"
                            } else {
                                "qid-header-only-p1"
                            };
                            write_http_json(
                                &mut sock,
                                200,
                                "OK",
                                &serde_json::json!({ "QueryExecutionId": qid }),
                            )
                            .await;
                        }
                        "AmazonAthena.GetQueryExecution" => {
                            let qid = body["QueryExecutionId"].as_str().unwrap_or("");
                            if qid == "qid-poll-500" {
                                write_http_json(
                                    &mut sock,
                                    500,
                                    "Internal Server Error",
                                    &serde_json::json!({
                                        "__type": "InternalServerException",
                                        "Message": "transient backend failure"
                                    }),
                                )
                                .await;
                            } else {
                                write_http_json(
                                    &mut sock,
                                    200,
                                    "OK",
                                    &serde_json::json!({
                                        "QueryExecution": {
                                            "QueryExecutionId": qid,
                                            "StatementType": "DML",
                                            "Status": { "State": "SUCCEEDED" }
                                        }
                                    }),
                                )
                                .await;
                            }
                        }
                        "AmazonAthena.GetQueryResults" => {
                            let qid = body["QueryExecutionId"].as_str().unwrap_or("");
                            if let Some(mr) = body["MaxResults"].as_u64() {
                                max_res.lock().unwrap().insert(qid.to_string(), mr);
                            }
                            let next = body["NextToken"].as_str();
                            match (qid, next) {
                                ("qid-unfinished", None) => {
                                    write_http_json(
                                        &mut sock,
                                        400,
                                        "Bad Request",
                                        &serde_json::json!({
                                            "__type": "com.amazonaws.athena#InvalidRequestException",
                                            "Message": "Query has not yet finished. Current state: RUNNING"
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-lim0-more", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "NextToken": "has-more-rows",
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "id", "Label": "id", "Type": "bigint" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "id" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-lim0-empty", None) => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "id", "Label": "id", "Type": "bigint" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "id" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-header-only-p1", None) => {
                                    // Page 1 returns ONLY the synthetic header row + NextToken
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "NextToken": "page-2-data",
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "id", "Label": "id", "Type": "bigint" },
                                                        { "Name": "label", "Label": "label", "Type": "varchar" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "id" }, { "VarCharValue": "label" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                ("qid-header-only-p1", Some("page-2-data")) => {
                                    // Page 2 returns [row1, row2]; row1 MUST NOT be stripped!
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({
                                            "ResultSet": {
                                                "ResultSetMetadata": {
                                                    "ColumnInfo": [
                                                        { "Name": "id", "Label": "id", "Type": "bigint" },
                                                        { "Name": "label", "Label": "label", "Type": "varchar" }
                                                    ]
                                                },
                                                "Rows": [
                                                    { "Data": [{ "VarCharValue": "1" }, { "VarCharValue": "first" }] },
                                                    { "Data": [{ "VarCharValue": "2" }, { "VarCharValue": "second" }] }
                                                ]
                                            }
                                        }),
                                    )
                                    .await;
                                }
                                _ => {
                                    write_http_json(
                                        &mut sock,
                                        200,
                                        "OK",
                                        &serde_json::json!({ "ResultSet": { "Rows": [] } }),
                                    )
                                    .await;
                                }
                            }
                        }
                        "AmazonAthena.StopQueryExecution" => {
                            if let Some(id) = body["QueryExecutionId"].as_str() {
                                stopped.lock().unwrap().push(id.to_string());
                            }
                            write_http_json(&mut sock, 200, "OK", &serde_json::json!({})).await;
                        }
                        _ => {}
                    }
                });
            }
        });

        let cfg = base_athena_cfg("us-east-1");
        let base_url = format!("http://127.0.0.1:{port}");
        let refresh_count = Arc::new(AtomicUsize::new(0));
        let rc = refresh_count.clone();
        let drv = AthenaDriver::connect_with_overrides(
            &cfg,
            &static_secrets(false),
            test_ssh(),
            ConnectOverrides {
                base_url: Some(&base_url),
                cred_refresher: Some(Arc::new(move || {
                    rc.fetch_add(1, Ordering::SeqCst);
                    Ok(AwsCredentials {
                        access_key_id: "AKIAUNEXPECTED".into(),
                        secret_access_key: "secret".into(),
                        session_token: None,
                    })
                })),
            },
        )
        .await
        .unwrap();

        // 1. 500 during GetQueryExecution polling triggers StopQueryExecution and surfaces Err.
        let poll_err = drv
            .execute_read("analytics", "SELECT * FROM poll_500_table", None)
            .await
            .unwrap_err();
        assert!(
            matches!(poll_err, MantaError::Driver(_)),
            "expected Driver error, got {poll_err:?}"
        );
        let stops = stopped_ids.lock().unwrap().clone();
        assert_eq!(
            stops.iter().filter(|id| id.as_str() == "qid-poll-500").count(),
            1,
            "expected StopQueryExecution once on poll 500 error, got {stops:?}"
        );

        // 2. "Query has not yet finished" surfaces as Err(Driver), NOT empty Ok(QueryResult).
        assert!(!is_no_results_error(&MantaError::Driver(
            "InvalidRequestException: Query has not yet finished".into()
        )));
        let unfinished_err = drv
            .execute_read("analytics", "SELECT * FROM unfinished_table", None)
            .await
            .unwrap_err();
        assert!(
            matches!(unfinished_err, MantaError::Driver(ref m) if m.contains("not yet finished")),
            "expected Driver error for unfinished query, got {unfinished_err:?}"
        );

        // 3. 403 AccessDeniedException fails fast WITHOUT invoking credential refresh.
        assert!(!should_retry_credentials(
            StatusCode::FORBIDDEN,
            Some("AccessDeniedException")
        ));
        assert!(!should_retry_credentials(
            StatusCode::FORBIDDEN,
            Some("AccessDenied")
        ));
        let denied_err = drv.list_databases().await.unwrap_err();
        assert!(
            matches!(denied_err, MantaError::Auth(_)),
            "expected Auth error, got {denied_err:?}"
        );
        assert_eq!(
            refresh_count.load(Ordering::SeqCst),
            0,
            "AccessDeniedException must not trigger credential refresh"
        );

        // 4. limit == Some(0): requests MaxResults == 1, strips header, reports accurate truncated.
        let lim0_more = drv
            .execute_read("analytics", "SELECT id FROM limit_zero_more", Some(0))
            .await
            .unwrap();
        assert!(lim0_more.rows.is_empty());
        assert!(lim0_more.truncated);
        assert_eq!(
            max_results_seen.lock().unwrap().get("qid-lim0-more").copied(),
            Some(1)
        );

        let lim0_empty = drv
            .execute_read("analytics", "SELECT id FROM limit_zero_empty", Some(0))
            .await
            .unwrap();
        assert!(lim0_empty.rows.is_empty());
        assert!(!lim0_empty.truncated);

        // 5. Page 1 returning [header] only + NextToken -> Page 2 [row1, row2] keeps BOTH rows.
        let header_only_p1 = drv
            .execute_read("analytics", "SELECT id, label FROM header_only_p1", None)
            .await
            .unwrap();
        assert_eq!(
            header_only_p1.rows,
            vec![
                vec![Value::Int(1), Value::Text("first".into())],
                vec![Value::Int(2), Value::Text("second".into())],
            ]
        );
        assert!(!header_only_p1.truncated);

        srv.abort();
    }
}
