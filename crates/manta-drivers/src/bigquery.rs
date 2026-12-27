//! Google BigQuery REST API v2 driver:
//! - Authentication: Service Account JSON (RS256 JWT exchange), Google ADC (`service_account`,
//!   `authorized_user`, and `gcloud auth print-access-token` CLI fallback), and Interactive Google
//!   OAuth 2.0 PKCE (`OAuthSession` with `client_secret` + keyring token persistence).
//! - Protocol: `jobs.query`, `jobs.getQueryResults`, `jobs.get`, `jobs.insert` (`dryRun`),
//!   `jobs.cancel` (cancel-on-drop via `AsyncCancelGuard`), `datasets.list`, `tables.list`,
//!   `tables.get`, and free `tabledata.list` browsing.
//! - Pay-per-scan cost protection: unfiltered/unsorted `fetch_page` uses free `tables.get` +
//!   `tabledata.list` (zero `POST /queries` calls); filtered/sorted `fetch_page` skips `COUNT(*)`.

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{
    BigQueryAuthMode, ConnectionConfig, EngineKind, EngineOptions, ResolvedSecrets,
};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, FailedRow, FailedStatement,
    ImportBatchMsg, ObjectSchema, PageRequest, QueryResult, ReadBatch, ReadSource, RowErrorPolicy,
    RowImportOutcome, RowImportPlan, RowImportProgress, RowMutation, SchemaSummary,
    ScriptRunResult, ScriptStatementOutcome, SortDirection, SortSpec, SqlChunk, SqlImportOutcome,
    SqlImportProgress, SqlStreamMsg, TokenPersistFn, Value, script_sql_preview,
};
use manta_core::{MantaError, Result};
use reqwest::header::{ACCEPT, CONTENT_TYPE, USER_AGENT};
use reqwest::{Method, StatusCode, Url};
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use crate::cloud_auth::sign_rs256_jwt;
use crate::http::{
    AsyncCancelGuard, AsyncJobPoller, HttpResponse, MantaHttpClient, PollOutcome,
};
use crate::oauth::{
    DEFAULT_TOKEN_EXPIRES_IN_SECS, OAuthProviderConfig, OAuthSession, REFRESH_LEEWAY_SECS,
    validate_endpoint_url,
};
use crate::sql_util::quote_ident;
use crate::ssh::SshTunnelManager;

const DEFAULT_BIGQUERY_HOST: &str = "bigquery.googleapis.com";
const DEFAULT_BIGQUERY_PORT: u16 = 443;
const GOOGLE_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const BIGQUERY_OAUTH_SCOPE: &str = "https://www.googleapis.com/auth/bigquery";
const JWT_BEARER_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const SA_JWT_TTL_SECS: i64 = 3_600;
const GCLOUD_TOKEN_CACHE_TTL_SECS: i64 = 300;
const GCLOUD_CMD_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CREDENTIAL_FILE_BYTES: usize = 1024 * 1024; // 1 MiB
const DEFAULT_QUERY_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_PAGE_RESULTS: usize = 10_000;
const MAX_METADATA_PAGES: usize = 100;
const MAX_TABLEDATA_PAGES: usize = 64;
const IMPORT_BATCH_ROWS: usize = 500;
const IMPORT_BATCH_MAX_SQL_BYTES: usize = 512 * 1024;
const MAX_ERROR_SNIPPET_CHARS: usize = 400;
const CLIENT_USER_AGENT: &str = concat!("manta/", env!("CARGO_PKG_VERSION"));

/// Google BigQuery REST API v2 driver adapter.
pub struct BigQueryDriver {
    client: BqClient,
    project_id: String,
    location: Option<String>,
    default_database: Option<String>,
    max_bytes_billed: Option<u64>,
    poller: AsyncJobPoller,
    closed: AtomicBool,
}

#[derive(Clone)]
struct BqClient {
    http: Arc<MantaHttpClient>,
    auth: Arc<BigQueryAuth>,
    active_queries: Arc<Mutex<HashMap<String, ActiveBqJob>>>,
    cancels_fired: Arc<AtomicU64>,
}

impl fmt::Debug for BigQueryDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BigQueryDriver")
            .field("base_url", &self.client.http.base_url())
            .field("auth", &self.client.auth)
            .field("project_id", &self.project_id)
            .field("location", &self.location)
            .field("default_database", &self.default_database)
            .field("max_bytes_billed", &self.max_bytes_billed)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish()
    }
}

struct ActiveBqJob {
    project_id: String,
    location: Option<String>,
    done_flag: Arc<AtomicBool>,
}

struct ExtractedBigQueryOptions {
    project_id: String,
    location: Option<String>,
    auth_mode: BigQueryAuthMode,
    service_account_path: Option<PathBuf>,
    oauth_client_id: Option<String>,
    max_bytes_billed: Option<u64>,
}

struct ResolvedEndpoint {
    remote_host: String,
    remote_port: u16,
    tls_enabled: bool,
}

#[derive(Default)]
struct ConnectOverrides<'a> {
    base_url: Option<&'a str>,
    token_uri: Option<&'a str>,
    adc_path: Option<&'a Path>,
    gcloud_program: Option<&'a str>,
}

impl BigQueryDriver {
    /// Connects to Google BigQuery using `EngineOptions::BigQuery` and verifies credentials
    /// with a zero-scan `datasets.list?maxResults=1` ping.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
        token_persist: Option<TokenPersistFn>,
    ) -> Result<Self> {
        Self::connect_with_overrides(cfg, secrets, ssh, token_persist, ConnectOverrides::default())
            .await
    }

    async fn connect_with_overrides(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
        token_persist: Option<TokenPersistFn>,
        overrides: ConnectOverrides<'_>,
    ) -> Result<Self> {
        let opts = extract_bigquery_options(cfg)?;
        let endpoint = resolve_endpoint(cfg, overrides.base_url)?;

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
            BigQueryAuth::resolve(&opts, secrets, token_persist, &overrides).await?,
        );

        let driver = Self {
            client: BqClient {
                http,
                auth,
                active_queries: Arc::new(Mutex::new(HashMap::new())),
                cancels_fired: Arc::new(AtomicU64::new(0)),
            },
            project_id: opts.project_id,
            location: opts.location,
            default_database: clean_opt(cfg.default_database.as_deref()).map(str::to_string),
            max_bytes_billed: opts.max_bytes_billed,
            poller: AsyncJobPoller::new(),
            closed: AtomicBool::new(false),
        };

        // Zero-scan liveness & credential check.
        driver.ping().await?;

        Ok(driver)
    }

    /// Number of server-side job cancellations fired (test/diagnostic hook).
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

    fn effective_dataset<'a>(&'a self, database: &'a str) -> Option<&'a str> {
        clean_opt(Some(database)).or(self.default_database.as_deref())
    }

    fn validate_read_query(sql: &str) -> Result<()> {
        let classification = QueryClassifier::classify(EngineKind::BigQuery, sql);
        if classification.kind != StatementKind::Read || classification.statement_count != 1 {
            return Err(MantaError::QueryRejected(format!(
                "BigQuery read-only execution rejected a non-read or multi-statement query: {}",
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

    /// Free liveness probe (`GET /datasets?maxResults=1`, zero bytes scanned).
    async fn ping(&self) -> Result<()> {
        let proj = encode_path_segment(&self.project_id)?;
        let url = self
            .client
            .http
            .url(&format!("/bigquery/v2/projects/{proj}/datasets?maxResults=1"));
        let resp = self.client.send_authed(Method::GET, &url, None, true).await?;
        check_bq_http_status(&resp, "BigQuery ping failed")?;
        Ok(())
    }

    async fn post_query(
        &self,
        dataset: Option<&str>,
        sql: &str,
        max_results: Option<usize>,
    ) -> Result<BqQueryResponse> {
        let proj = encode_path_segment(&self.project_id)?;
        let url = self
            .client
            .http
            .url(&format!("/bigquery/v2/projects/{proj}/queries"));
        let mut payload = serde_json::Map::new();
        payload.insert("query".into(), serde_json::Value::String(sql.into()));
        payload.insert("useLegacySql".into(), serde_json::Value::Bool(false));
        payload.insert(
            "timeoutMs".into(),
            serde_json::Value::Number(DEFAULT_QUERY_TIMEOUT_MS.into()),
        );
        if let Some(ds) = dataset.and_then(|s| clean_opt(Some(s))) {
            payload.insert(
                "defaultDataset".into(),
                serde_json::json!({
                    "datasetId": ds,
                    "projectId": self.project_id,
                }),
            );
        }
        if let Some(loc) = self.location.as_deref() {
            payload.insert("location".into(), serde_json::Value::String(loc.into()));
        }
        if let Some(cap) = self.max_bytes_billed {
            payload.insert(
                "maximumBytesBilled".into(),
                serde_json::Value::String(cap.to_string()),
            );
        }
        if let Some(mr) = max_results {
            payload.insert("maxResults".into(), serde_json::Value::Number((mr as u64).into()));
        }

        let resp = self
            .client
            .send_authed(Method::POST, &url, Some(&serde_json::Value::Object(payload)), false)
            .await?;
        check_bq_http_status(&resp, "BigQuery query failed")?;
        let parsed: BqQueryResponse = resp.json()?;
        check_bq_response_errors(&parsed.errors)?;
        Ok(parsed)
    }

    async fn get_job(
        &self,
        job_project: &str,
        job_id: &str,
        location: Option<&str>,
    ) -> Result<BqJobResource> {
        let proj = encode_path_segment(job_project)?;
        let jid = encode_path_segment(job_id)?;
        let path = match location.and_then(|s| clean_opt(Some(s))) {
            Some(loc) => format!(
                "/bigquery/v2/projects/{proj}/jobs/{jid}?location={}",
                encode_query_value(loc)
            ),
            None => format!("/bigquery/v2/projects/{proj}/jobs/{jid}"),
        };
        let url = self.client.http.url(&path);
        let resp = self.client.send_authed(Method::GET, &url, None, true).await?;
        check_bq_http_status(&resp, "BigQuery jobs.get failed")?;
        let parsed: BqJobResource = resp.json()?;
        check_bq_job_status_error(&parsed.status)?;
        Ok(parsed)
    }

    async fn insert_dry_run_job(
        &self,
        dataset: Option<&str>,
        sql: &str,
    ) -> Result<BqJobResource> {
        let proj = encode_path_segment(&self.project_id)?;
        let url = self.client.http.url(&format!("/bigquery/v2/projects/{proj}/jobs"));

        let mut query_cfg = serde_json::Map::new();
        query_cfg.insert("query".into(), serde_json::Value::String(sql.into()));
        query_cfg.insert("useLegacySql".into(), serde_json::Value::Bool(false));
        if let Some(ds) = dataset.and_then(|s| clean_opt(Some(s))) {
            query_cfg.insert(
                "defaultDataset".into(),
                serde_json::json!({
                    "datasetId": ds,
                    "projectId": self.project_id,
                }),
            );
        }

        let mut body = serde_json::Map::new();
        body.insert(
            "configuration".into(),
            serde_json::json!({
                "dryRun": true,
                "query": serde_json::Value::Object(query_cfg),
            }),
        );
        if let Some(loc) = self.location.as_deref() {
            body.insert(
                "jobReference".into(),
                serde_json::json!({ "location": loc }),
            );
        }

        let resp = self
            .client
            .send_authed(Method::POST, &url, Some(&serde_json::Value::Object(body)), false)
            .await?;
        check_bq_http_status(&resp, "BigQuery dryRun job failed")?;
        let parsed: BqJobResource = resp.json()?;
        check_bq_job_status_error(&parsed.status)?;
        Ok(parsed)
    }

    async fn get_table_meta(
        &self,
        project: &str,
        dataset: &str,
        table: &str,
    ) -> Result<(StatusCode, Option<BqTableResource>)> {
        let proj = encode_path_segment(project)?;
        let ds = encode_path_segment(dataset)?;
        let tbl = encode_path_segment(table)?;
        let url = self.client.http.url(&format!(
            "/bigquery/v2/projects/{proj}/datasets/{ds}/tables/{tbl}"
        ));
        let resp = self.client.send_authed(Method::GET, &url, None, true).await?;
        if resp.status == StatusCode::NOT_FOUND {
            return Ok((StatusCode::NOT_FOUND, None));
        }
        check_bq_http_status(&resp, "BigQuery tables.get failed")?;
        let parsed: BqTableResource = resp.json()?;
        Ok((resp.status, Some(parsed)))
    }

    async fn list_tabledata(
        &self,
        project: &str,
        dataset: &str,
        table: &str,
        start_index: u64,
        max_results: usize,
        page_token: Option<&str>,
    ) -> Result<(StatusCode, HttpResponse)> {
        let proj = encode_path_segment(project)?;
        let ds = encode_path_segment(dataset)?;
        let tbl = encode_path_segment(table)?;
        let mut qs = vec![format!("maxResults={max_results}")];
        if let Some(pt) = page_token.and_then(|s| clean_opt(Some(s))) {
            qs.push(format!("pageToken={}", encode_query_value(pt)));
        } else {
            qs.push(format!("startIndex={start_index}"));
        }
        let url = self.client.http.url(&format!(
            "/bigquery/v2/projects/{proj}/datasets/{ds}/tables/{tbl}/data?{}",
            qs.join("&")
        ));
        let resp = self.client.send_authed(Method::GET, &url, None, true).await?;
        Ok((resp.status, resp))
    }

    /// Executes a SQL statement via `jobs.query` + optional `jobs.getQueryResults` polling/pagination,
    /// returning both the decoded `QueryResult` and the resolved `(job_project, job_id, job_location)`.
    async fn execute_sql_with_job_ref(
        &self,
        dataset: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<(QueryResult, Option<(String, String, Option<String>)>)> {
        let start = Instant::now();
        let initial_max = match limit {
            Some(0) => Some(0),
            Some(l) => Some(l.saturating_add(1).min(DEFAULT_PAGE_RESULTS)),
            None => Some(DEFAULT_PAGE_RESULTS),
        };
        let first = self.post_query(dataset, sql, initial_max).await?;
        let job_ref_tuple = first.job_reference.as_ref().and_then(|jr| {
            let jid = clean_opt(jr.job_id.as_deref())?.to_string();
            let jproj = clean_opt(jr.project_id.as_deref())
                .unwrap_or(&self.project_id)
                .to_string();
            let jloc = clean_opt(jr.location.as_deref())
                .or(self.location.as_deref())
                .map(str::to_string);
            Some((jproj, jid, jloc))
        });

        let mut fields = first
            .schema
            .as_ref()
            .map(|s| s.fields.clone())
            .unwrap_or_default();
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut truncated = false;
        let mut rows_affected = parse_rows_affected(&first);

        if first.job_complete {
            if let Some(raw_rows) = first.rows {
                append_bq_rows(&fields, raw_rows, limit, &mut rows, &mut truncated);
            }
            if !truncated
                && first.page_token.is_some()
                && let Some(lim) = limit
                && rows.len() >= lim
            {
                truncated = true;
            }
            if truncated || first.page_token.is_none() || job_ref_tuple.is_none() {
                return Ok((
                    QueryResult {
                        columns: fields_to_column_infos(&fields),
                        rows,
                        rows_affected,
                        execution_time_ms: start.elapsed().as_millis() as u64,
                        truncated,
                        total_count: None,
                        row_ids: Vec::new(),
                    },
                    job_ref_tuple,
                ));
            }
        }

        let (job_project, job_id, job_location) = job_ref_tuple.clone().ok_or_else(|| {
            MantaError::Driver(
                "BigQuery incomplete or paginated query response missing jobReference.jobId".into(),
            )
        })?;
        let (done_flag, guard) =
            self.client.arm_job_cancel(&job_project, &job_id, job_location.as_deref());

        struct PollState {
            job_complete: bool,
            page_token: Option<String>,
            fields: Vec<BqTableFieldSchema>,
            rows: Vec<Vec<Value>>,
            truncated: bool,
            rows_affected: u64,
        }

        let initial_state = PollState {
            job_complete: first.job_complete,
            page_token: first.page_token,
            fields: std::mem::take(&mut fields),
            rows: std::mem::take(&mut rows),
            truncated,
            rows_affected,
        };

        let client = self.client.clone();
        let job_project_c = job_project.clone();
        let job_id_c = job_id.clone();
        let job_location_c = job_location.clone();
        let done_c = done_flag.clone();

        let final_state = self
            .poller
            .poll_with_state(initial_state, guard, move |state| {
                let client = client.clone();
                let job_project = job_project_c.clone();
                let job_id = job_id_c.clone();
                let job_location = job_location_c.clone();
                let done_flag = done_c.clone();
                Box::pin(async move {
                    let page_max = match limit {
                        Some(l) => {
                            let rem = l.saturating_sub(state.rows.len()).saturating_add(1);
                            Some(rem.min(DEFAULT_PAGE_RESULTS))
                        }
                        None => Some(DEFAULT_PAGE_RESULTS),
                    };
                    let page = match client
                        .get_query_results(
                            &job_project,
                            &job_id,
                            job_location.as_deref(),
                            state.page_token.as_deref(),
                            page_max,
                        )
                        .await
                    {
                        Ok(p) => p,
                        Err(e) => {
                            client.untrack_job(&job_id, &done_flag);
                            return Err(e);
                        }
                    };

                    if !page.job_complete {
                        return Ok(PollOutcome::Pending);
                    }

                    state.job_complete = true;
                    if state.fields.is_empty()
                        && let Some(schema) = page.schema.as_ref()
                    {
                        state.fields = schema.fields.clone();
                    }
                    let page_affected = parse_rows_affected(&page);
                    if page_affected > 0 {
                        state.rows_affected = page_affected;
                    }
                    if let Some(raw_rows) = page.rows {
                        append_bq_rows(
                            &state.fields,
                            raw_rows,
                            limit,
                            &mut state.rows,
                            &mut state.truncated,
                        );
                    }
                    if !state.truncated
                        && page.page_token.is_some()
                        && let Some(lim) = limit
                        && state.rows.len() >= lim
                    {
                        state.truncated = true;
                    }

                    if state.truncated || page.page_token.is_none() {
                        client.untrack_job(&job_id, &done_flag);
                        return Ok(PollOutcome::Complete(std::mem::replace(
                            state,
                            PollState {
                                job_complete: true,
                                page_token: None,
                                fields: Vec::new(),
                                rows: Vec::new(),
                                truncated: false,
                                rows_affected: 0,
                            },
                        )));
                    }

                    state.page_token = page.page_token;
                    Ok(PollOutcome::Continue)
                })
            })
            .await?;

        rows_affected = final_state.rows_affected;
        Ok((
            QueryResult {
                columns: fields_to_column_infos(&final_state.fields),
                rows: final_state.rows,
                rows_affected,
                execution_time_ms: start.elapsed().as_millis() as u64,
                truncated: final_state.truncated,
                total_count: None,
                row_ids: Vec::new(),
            },
            job_ref_tuple,
        ))
    }

    async fn execute_read_internal(
        &self,
        dataset: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        self.ensure_open()?;
        Self::validate_read_query(sql)?;
        let clean = Self::prepare_statement_sql(sql)?;
        let (res, _) = self.execute_sql_with_job_ref(dataset, clean, limit).await?;
        Ok(res)
    }

    async fn execute_write_internal(
        &self,
        dataset: Option<&str>,
        sql: &str,
    ) -> Result<QueryResult> {
        self.ensure_open()?;
        let clean = Self::prepare_statement_sql(sql)?;
        let (res, _) = self.execute_sql_with_job_ref(dataset, clean, None).await?;
        Ok(res)
    }

    async fn fetch_page_via_query(
        &self,
        project: &str,
        dataset: &str,
        table: &str,
        req: &PageRequest,
    ) -> Result<QueryResult> {
        let page_sql = build_bigquery_page_sql(project, dataset, table, req);
        // Layer 2 read safety guard: classify BEFORE any HTTP call.
        Self::validate_read_query(&page_sql)?;
        let clean = Self::prepare_statement_sql(&page_sql)?;
        let (mut res, _) = self
            .execute_sql_with_job_ref(Some(dataset), clean, Some(req.limit))
            .await?;
        // Skip SELECT COUNT(*) on filtered/sorted page reads to avoid double scan cost.
        res.total_count = None;
        Ok(res)
    }

    async fn stream_query(
        &self,
        dataset: Option<&str>,
        sql: &str,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        let batch_size = batch.max(1);
        let first = self
            .post_query(dataset, sql, Some(DEFAULT_PAGE_RESULTS))
            .await?;
        let job_ref_tuple = first.job_reference.as_ref().and_then(|jr| {
            let jid = clean_opt(jr.job_id.as_deref())?.to_string();
            let jproj = clean_opt(jr.project_id.as_deref())
                .unwrap_or(&self.project_id)
                .to_string();
            let jloc = clean_opt(jr.location.as_deref())
                .or(self.location.as_deref())
                .map(str::to_string);
            Some((jproj, jid, jloc))
        });

        let mut fields = first
            .schema
            .as_ref()
            .map(|s| s.fields.clone())
            .unwrap_or_default();
        let mut columns_sent = false;
        let mut pending: Vec<Vec<Value>> = Vec::with_capacity(batch_size.min(1024));
        let mut sent = 0u64;

        if first.job_complete {
            if tx
                .send(ReadBatch::Columns(fields_to_column_infos(&fields)))
                .await
                .is_err()
            {
                if first.page_token.is_some()
                    && let Some((jproj, jid, jloc)) = job_ref_tuple.as_ref()
                {
                    send_bq_cancel(
                        &self.client.http,
                        &self.client.auth,
                        jproj,
                        jid,
                        jloc.as_deref(),
                        &self.client.cancels_fired,
                    )
                    .await;
                }
                return Ok(0);
            }
            columns_sent = true;
            if let Some(raw_rows) = first.rows
                && !emit_bq_stream_rows(&tx, &fields, raw_rows, batch_size, &mut pending, &mut sent)
                    .await
            {
                if first.page_token.is_some()
                    && let Some((jproj, jid, jloc)) = job_ref_tuple.as_ref()
                {
                    send_bq_cancel(
                        &self.client.http,
                        &self.client.auth,
                        jproj,
                        jid,
                        jloc.as_deref(),
                        &self.client.cancels_fired,
                    )
                    .await;
                }
                return Ok(sent);
            }
            if first.page_token.is_none() || job_ref_tuple.is_none() {
                if !pending.is_empty() {
                    let n = pending.len() as u64;
                    if tx.send(ReadBatch::Rows(pending)).await.is_ok() {
                        sent += n;
                    }
                }
                return Ok(sent);
            }
        }

        let (job_project, job_id, job_location) = job_ref_tuple.ok_or_else(|| {
            MantaError::Driver(
                "BigQuery incomplete or paginated stream missing jobReference.jobId".into(),
            )
        })?;
        let (done_flag, guard) =
            self.client.arm_job_cancel(&job_project, &job_id, job_location.as_deref());

        struct StreamState {
            page_token: Option<String>,
            fields: Vec<BqTableFieldSchema>,
            columns_sent: bool,
            pending: Vec<Vec<Value>>,
            sent: u64,
        }

        let initial_state = StreamState {
            page_token: first.page_token,
            fields: std::mem::take(&mut fields),
            columns_sent,
            pending,
            sent,
        };

        let client = self.client.clone();
        let job_project_c = job_project.clone();
        let job_id_c = job_id.clone();
        let job_location_c = job_location.clone();
        let done_c = done_flag.clone();

        let total_sent = self
            .poller
            .poll_with_state(initial_state, guard, move |state| {
                let client = client.clone();
                let job_project = job_project_c.clone();
                let job_id = job_id_c.clone();
                let job_location = job_location_c.clone();
                let done_flag = done_c.clone();
                let tx = tx.clone();
                Box::pin(async move {
                    let page = match client
                        .get_query_results(
                            &job_project,
                            &job_id,
                            job_location.as_deref(),
                            state.page_token.as_deref(),
                            Some(DEFAULT_PAGE_RESULTS),
                        )
                        .await
                    {
                        Ok(p) => p,
                        Err(e) => {
                            client.untrack_job(&job_id, &done_flag);
                            return Err(e);
                        }
                    };

                    if !page.job_complete {
                        return Ok(PollOutcome::Pending);
                    }

                    if !state.columns_sent {
                        if let Some(schema) = page.schema.as_ref() {
                            state.fields = schema.fields.clone();
                        }
                        if tx
                            .send(ReadBatch::Columns(fields_to_column_infos(&state.fields)))
                            .await
                            .is_err()
                        {
                            if client.claim_job_cancel(&job_id, &done_flag) {
                                send_bq_cancel(
                                    &client.http,
                                    &client.auth,
                                    &job_project,
                                    &job_id,
                                    job_location.as_deref(),
                                    &client.cancels_fired,
                                )
                                .await;
                            }
                            return Ok(PollOutcome::Complete(state.sent));
                        }
                        state.columns_sent = true;
                    }

                    if let Some(raw_rows) = page.rows
                        && !emit_bq_stream_rows(
                            &tx,
                            &state.fields,
                            raw_rows,
                            batch_size,
                            &mut state.pending,
                            &mut state.sent,
                        )
                        .await
                    {
                        if client.claim_job_cancel(&job_id, &done_flag) {
                            send_bq_cancel(
                                &client.http,
                                &client.auth,
                                &job_project,
                                &job_id,
                                job_location.as_deref(),
                                &client.cancels_fired,
                            )
                            .await;
                        }
                        return Ok(PollOutcome::Complete(state.sent));
                    }

                    if page.page_token.is_none() {
                        if !state.pending.is_empty() {
                            let chunk = std::mem::take(&mut state.pending);
                            let n = chunk.len() as u64;
                            if tx.send(ReadBatch::Rows(chunk)).await.is_ok() {
                                state.sent += n;
                            }
                        }
                        client.untrack_job(&job_id, &done_flag);
                        return Ok(PollOutcome::Complete(state.sent));
                    }

                    state.page_token = page.page_token;
                    Ok(PollOutcome::Continue)
                })
            })
            .await?;

        Ok(total_sent)
    }

    async fn fetch_columns_via_information_schema(
        &self,
        project: &str,
        dataset: &str,
    ) -> Result<HashMap<String, Vec<ColumnInfo>>> {
        let sql = format!(
            "SELECT table_name, column_name, data_type, is_nullable, column_default \
             FROM {}.{}.INFORMATION_SCHEMA.COLUMNS \
             ORDER BY table_name, ordinal_position",
            quote_ident(EngineKind::BigQuery, project),
            quote_ident(EngineKind::BigQuery, dataset),
        );
        let res = self.execute_read_internal(Some(dataset), &sql, None).await?;
        let mut by_table: HashMap<String, Vec<ColumnInfo>> = HashMap::new();
        for row in res.rows {
            if row.len() < 4 {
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
            by_table.entry(table_name).or_default().push(ColumnInfo {
                name: col_name,
                data_type,
                nullable,
                default_value,
                ..Default::default()
            });
        }
        Ok(by_table)
    }
}

#[async_trait]
impl DriverAdapter for BigQueryDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::BigQuery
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
        let proj = encode_path_segment(&self.project_id)?;
        let mut datasets = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..MAX_METADATA_PAGES {
            let path = match page_token.as_deref() {
                Some(pt) => format!(
                    "/bigquery/v2/projects/{proj}/datasets?maxResults=1000&pageToken={}",
                    encode_query_value(pt)
                ),
                None => format!("/bigquery/v2/projects/{proj}/datasets?maxResults=1000"),
            };
            let url = self.client.http.url(&path);
            let resp = self.client.send_authed(Method::GET, &url, None, true).await?;
            check_bq_http_status(&resp, "BigQuery datasets.list failed")?;
            let parsed: BqDatasetListResponse = resp.json()?;
            for ds in parsed.datasets {
                if let Some(id) = clean_opt(ds.dataset_reference.dataset_id.as_deref()) {
                    datasets.push(id.to_string());
                }
            }
            page_token = clean_opt(parsed.next_page_token.as_deref()).map(str::to_string);
            if page_token.is_none() {
                break;
            }
        }
        Ok(datasets)
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        self.ensure_open()?;

        if let Some(obj) = object {
            let (project, dataset, table) =
                split_bq_object(&self.project_id, self.effective_dataset(database), obj)?;
            let (status, meta) = self.get_table_meta(&project, &dataset, &table).await?;
            if status == StatusCode::NOT_FOUND {
                return Err(MantaError::Driver(format!("object not found: {obj}")));
            }
            let tbl = meta.ok_or_else(|| MantaError::Driver(format!("object not found: {obj}")))?;
            let columns = tbl
                .schema
                .as_ref()
                .map(|s| fields_to_column_infos(&s.fields))
                .unwrap_or_default();
            return Ok(SchemaSummary {
                database: dataset,
                objects: vec![ObjectSchema {
                    name: table,
                    schema: None,
                    kind: map_bq_table_kind(tbl.table_type.as_deref()),
                    columns,
                    indexes: Vec::new(),
                    foreign_keys: Vec::new(),
                }],
            });
        }

        let dataset = self
            .effective_dataset(database)
            .ok_or_else(|| MantaError::Driver("no BigQuery dataset selected".into()))?
            .to_string();
        let proj_enc = encode_path_segment(&self.project_id)?;
        let ds_enc = encode_path_segment(&dataset)?;

        let mut table_entries: Vec<(String, Option<String>)> = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..MAX_METADATA_PAGES {
            let path = match page_token.as_deref() {
                Some(pt) => format!(
                    "/bigquery/v2/projects/{proj_enc}/datasets/{ds_enc}/tables?maxResults=1000&pageToken={}",
                    encode_query_value(pt)
                ),
                None => format!(
                    "/bigquery/v2/projects/{proj_enc}/datasets/{ds_enc}/tables?maxResults=1000"
                ),
            };
            let url = self.client.http.url(&path);
            let resp = self.client.send_authed(Method::GET, &url, None, true).await?;
            check_bq_http_status(&resp, "BigQuery tables.list failed")?;
            let parsed: BqTableListResponse = resp.json()?;
            for item in parsed.tables {
                if let Some(tid) = clean_opt(item.table_reference.table_id.as_deref()) {
                    table_entries.push((tid.to_string(), item.table_type));
                }
            }
            page_token = clean_opt(parsed.next_page_token.as_deref()).map(str::to_string);
            if page_token.is_none() {
                break;
            }
        }

        if table_entries.is_empty() {
            return Ok(SchemaSummary {
                database: dataset,
                objects: Vec::new(),
            });
        }

        // Primary: batch column lookup via INFORMATION_SCHEMA.COLUMNS.
        // Fallback: free tables.get per table if INFORMATION_SCHEMA fails (e.g. location mismatch
        // or metadata-only IAM permissions).
        let mut cols_by_table = match self
            .fetch_columns_via_information_schema(&self.project_id, &dataset)
            .await
        {
            Ok(map) => Some(map),
            Err(MantaError::Connection(e)) => return Err(MantaError::Connection(e)),
            Err(_) => None,
        };

        let mut objects = Vec::with_capacity(table_entries.len());
        for (table_name, table_type) in table_entries {
            let columns = if let Some(map) = cols_by_table.as_mut() {
                map.remove(&table_name).unwrap_or_default()
            } else {
                match self
                    .get_table_meta(&self.project_id, &dataset, &table_name)
                    .await
                {
                    Ok((_, Some(tbl))) => tbl
                        .schema
                        .as_ref()
                        .map(|s| fields_to_column_infos(&s.fields))
                        .unwrap_or_default(),
                    Ok((_, None)) => Vec::new(),
                    Err(e @ (MantaError::Auth(_) | MantaError::Connection(_))) => return Err(e),
                    Err(_) => Vec::new(),
                }
            };

            objects.push(ObjectSchema {
                name: table_name,
                schema: None,
                kind: map_bq_table_kind(table_type.as_deref()),
                columns,
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            });
        }

        Ok(SchemaSummary {
            database: dataset,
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
        let (project, dataset, table) =
            split_bq_object(&self.project_id, self.effective_dataset(database), name)?;
        let (status, meta) = self.get_table_meta(&project, &dataset, &table).await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let Some(tbl) = meta else {
            return Ok(None);
        };
        let query = tbl
            .view
            .and_then(|v| v.query)
            .or_else(|| tbl.materialized_view.and_then(|mv| mv.query))
            .and_then(|q| {
                let trimmed = q.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            });
        Ok(query)
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        self.ensure_open()?;
        let (project, dataset, table) =
            split_bq_object(&self.project_id, self.effective_dataset(database), &req.object)?;

        let has_filter = clean_opt(req.filter.as_deref()).is_some();
        let has_sort = !req.sort.is_empty();

        if !has_filter && !has_sort {
            // Free path: tables.get (schema + numRows) + tabledata.list (ZERO POST /queries!).
            let start = Instant::now();
            let (meta_status, meta_opt) = self.get_table_meta(&project, &dataset, &table).await?;
            if meta_status == StatusCode::NOT_FOUND {
                return Err(MantaError::Driver(format!(
                    "BigQuery table not found: {project}.{dataset}.{table}"
                )));
            }
            let meta = meta_opt.ok_or_else(|| {
                MantaError::Driver(format!("BigQuery table metadata missing for {table}"))
            })?;

            let requires_query_fallback = meta.table_type.as_deref().is_some_and(|t| {
                t.eq_ignore_ascii_case("VIEW")
                    || t.eq_ignore_ascii_case("MATERIALIZED_VIEW")
                    || t.eq_ignore_ascii_case("EXTERNAL")
            });
            if requires_query_fallback {
                return self.fetch_page_via_query(&project, &dataset, &table, &req).await;
            }

            let fields = meta
                .schema
                .as_ref()
                .map(|s| s.fields.clone())
                .unwrap_or_default();
            let meta_num_rows = meta
                .num_rows
                .as_deref()
                .and_then(|s| s.trim().parse::<u64>().ok());

            if req.limit == 0 {
                return Ok(QueryResult {
                    columns: fields_to_column_infos(&fields),
                    rows: Vec::new(),
                    rows_affected: 0,
                    execution_time_ms: start.elapsed().as_millis() as u64,
                    truncated: meta_num_rows.is_some_and(|n| req.offset < n),
                    total_count: meta_num_rows,
                    row_ids: Vec::new(),
                });
            }

            let mut rows = Vec::new();
            let mut truncated = false;
            let mut page_token: Option<String> = None;
            let mut data_total_rows: Option<u64> = None;

            for page_idx in 0..MAX_TABLEDATA_PAGES {
                let remaining = req.limit.saturating_sub(rows.len());
                if remaining == 0 {
                    break;
                }
                let (data_status, data_resp) = self
                    .list_tabledata(
                        &project,
                        &dataset,
                        &table,
                        req.offset,
                        remaining,
                        page_token.as_deref(),
                    )
                    .await?;

                // BigQuery returns 400 on tabledata.list for views/external tables; fall back cleanly.
                if page_idx == 0
                    && data_status == StatusCode::BAD_REQUEST
                    && is_tabledata_unsupported_error(&data_resp)
                {
                    return self.fetch_page_via_query(&project, &dataset, &table, &req).await;
                }
                check_bq_http_status(&data_resp, "BigQuery tabledata.list failed")?;
                let parsed: BqTableDataListResponse = data_resp.json()?;

                if data_total_rows.is_none() {
                    data_total_rows = parsed
                        .total_rows
                        .as_deref()
                        .and_then(|s| s.trim().parse::<u64>().ok());
                }
                let before_len = rows.len();
                if let Some(raw_rows) = parsed.rows {
                    append_bq_rows(&fields, raw_rows, Some(req.limit), &mut rows, &mut truncated);
                }
                page_token = clean_opt(parsed.page_token.as_deref()).map(str::to_string);

                if rows.len() >= req.limit || page_token.is_none() || rows.len() == before_len {
                    break;
                }
            }

            let total_count = meta_num_rows.or(data_total_rows);
            if !truncated {
                truncated = match total_count {
                    Some(total) => req.offset.saturating_add(rows.len() as u64) < total,
                    None => page_token.is_some(),
                };
            }

            return Ok(QueryResult {
                columns: fields_to_column_infos(&fields),
                rows,
                rows_affected: 0,
                execution_time_ms: start.elapsed().as_millis() as u64,
                truncated,
                total_count,
                row_ids: Vec::new(),
            });
        }

        // Filtered or sorted path: single jobs.query, skipping COUNT(*) (total_count = None).
        self.fetch_page_via_query(&project, &dataset, &table, &req)
            .await
    }

    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let ds = self.effective_dataset(database);
        self.execute_read_internal(ds, query, limit).await
    }

    async fn explain_query(
        &self,
        database: &str,
        sql: &str,
        analyze: bool,
    ) -> Result<Option<QueryResult>> {
        self.ensure_open()?;
        // Layer 2 read safety guard BEFORE any GCP request.
        Self::validate_read_query(sql)?;
        let clean = Self::prepare_statement_sql(sql)?;
        let dataset = self.effective_dataset(database);
        let start = Instant::now();

        let (mode, job) = if !analyze {
            let dry_job = self.insert_dry_run_job(dataset, clean).await?;
            ("dry_run", dry_job)
        } else {
            let (_res, job_ref) = self
                .execute_sql_with_job_ref(dataset, clean, Some(0))
                .await?;
            let (jproj, jid, jloc) = job_ref.ok_or_else(|| {
                MantaError::Driver(
                    "BigQuery EXPLAIN ANALYZE query did not return a jobReference.jobId".into(),
                )
            })?;
            let full_job = self.get_job(&jproj, &jid, jloc.as_deref()).await?;
            ("query_plan", full_job)
        };

        let query_stats = job.statistics.as_ref().and_then(|s| s.query.as_ref());
        let total_bytes_processed = query_stats
            .and_then(|q| q.total_bytes_processed.as_deref())
            .or_else(|| {
                job.statistics
                    .as_ref()
                    .and_then(|s| s.total_bytes_processed.as_deref())
            })
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let statement_type = query_stats
            .and_then(|q| q.statement_type.as_deref())
            .and_then(|s| clean_opt(Some(s)))
            .unwrap_or("SELECT")
            .to_string();
        let referenced_tables: Vec<String> = query_stats
            .map(|q| {
                q.referenced_tables
                    .iter()
                    .filter_map(format_table_reference)
                    .collect()
            })
            .unwrap_or_default();
        let stages: Vec<serde_json::Value> = if analyze {
            query_stats
                .map(|q| q.query_plan.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let payload = serde_json::json!({
            "mode": mode,
            "total_bytes_processed": total_bytes_processed,
            "statement_type": statement_type,
            "referenced_tables": referenced_tables,
            "stages": stages,
        });

        Ok(Some(QueryResult {
            columns: vec![ColumnInfo {
                name: "bigquery_explain_json".into(),
                data_type: "JSON".into(),
                nullable: false,
                ..Default::default()
            }],
            rows: vec![vec![Value::Json(payload)]],
            rows_affected: 0,
            execution_time_ms: start.elapsed().as_millis() as u64,
            truncated: false,
            total_count: Some(1),
            row_ids: Vec::new(),
        }))
    }

    async fn stream_read(
        &self,
        database: &str,
        source: ReadSource,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        self.ensure_open()?;
        let (sql, dataset) = match source {
            ReadSource::Query(sql) => (
                sql,
                self.effective_dataset(database).map(str::to_string),
            ),
            ReadSource::Object {
                object,
                filter,
                sort,
            } => {
                let (project, ds, table) =
                    split_bq_object(&self.project_id, self.effective_dataset(database), &object)?;
                let sql = build_bigquery_select_sql(
                    &project,
                    &ds,
                    &table,
                    filter.as_deref(),
                    &sort,
                );
                (sql, Some(ds))
            }
        };
        Self::validate_read_query(&sql)?;
        let clean = Self::prepare_statement_sql(&sql)?;
        self.stream_query(dataset.as_deref(), clean, batch, tx).await
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let ds = self.effective_dataset(database);
        self.execute_write_internal(ds, statement).await
    }

    async fn apply_edits(&self, _database: &str, _table: &str, _edits: &[CellEdit]) -> Result<u64> {
        Err(MantaError::Unsupported(
            "BigQuery does not support inline cell editing; use the Query editor instead".into(),
        ))
    }

    async fn apply_mutations(
        &self,
        _database: &str,
        _table: &str,
        _mutations: &[RowMutation],
    ) -> Result<u64> {
        Err(MantaError::Unsupported(
            "BigQuery does not support transactional row mutations; use the Query editor instead"
                .into(),
        ))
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
            return Err(MantaError::Unsupported(
                "BigQuery REST API is stateless across HTTP requests and does not support single-transaction row import; disable single_transaction"
                    .into(),
            ));
        }
        if plan.on_error == RowErrorPolicy::Rollback {
            return Err(MantaError::Unsupported(
                "BigQuery REST API does not support rollback row-import policy; use StopKeep or Skip"
                    .into(),
            ));
        }
        if plan.columns.is_empty() {
            return Err(MantaError::QueryRejected(
                "import requires at least one column".into(),
            ));
        }

        let (project, dataset, table) = split_bq_object(
            &self.project_id,
            self.effective_dataset(database),
            &plan.target_table,
        )?;

        if let Some(ddl) = &plan.create_table_sql {
            self.execute_write_internal(Some(&dataset), ddl).await?;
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
                let batch_sql = build_bigquery_batch_insert_sql(
                    &project,
                    &dataset,
                    &table,
                    &plan.columns,
                    &row_slices,
                )?;

                let batch_ok = if batch_sql.len() <= IMPORT_BATCH_MAX_SQL_BYTES {
                    self.execute_write_internal(Some(&dataset), &batch_sql)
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

                // Fallback row-by-row when batch fails or exceeds SQL payload limit.
                let mut step_ok = 0u64;
                let mut step_failed = Vec::new();
                let mut last_rn = slice.first().map_or(0, |r| r.row_number);
                for row in slice {
                    let one_sql = build_bigquery_batch_insert_sql(
                        &project,
                        &dataset,
                        &table,
                        &plan.columns,
                        &[row.values.as_slice()],
                    )?;
                    match self.execute_write_internal(Some(&dataset), &one_sql).await {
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
            return Err(MantaError::Unsupported(
                "BigQuery REST API is stateless across HTTP requests and does not support single-transaction SQL import; disable single_transaction"
                    .into(),
            ));
        }
        let ds = self.effective_dataset(database);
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
                    match self.execute_write_internal(ds, &sql).await {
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
                "BigQuery REST API is stateless across HTTP requests; run scripts without wrap_tx"
                    .into(),
            ));
        }
        if statements.is_empty() {
            return Ok(ScriptRunResult::default());
        }

        let ds = self.effective_dataset(database);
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
            let (res, _) = self
                .execute_sql_with_job_ref(ds, clean, row_limit)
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
        let active: Vec<(String, ActiveBqJob)> = {
            self.client
                .active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .collect()
        };
        for (job_id, job) in active {
            if !job.done_flag.swap(true, Ordering::SeqCst) {
                send_bq_cancel(
                    &self.client.http,
                    &self.client.auth,
                    &job.project_id,
                    &job_id,
                    job.location.as_deref(),
                    &self.client.cancels_fired,
                )
                .await;
            }
        }
        Ok(())
    }
}

impl BqClient {
    async fn send_authed(
        &self,
        method: Method,
        url: &str,
        body: Option<&serde_json::Value>,
        retry_idempotent: bool,
    ) -> Result<HttpResponse> {
        let mut token = self.auth.bearer_token(&self.http).await?;
        for attempt in 0..2 {
            let mut req = self
                .http
                .client()
                .request(method.clone(), url)
                .header(ACCEPT, "application/json")
                .header(USER_AGENT, CLIENT_USER_AGENT)
                .bearer_auth(&token);
            if let Some(json) = body {
                req = req.header(CONTENT_TYPE, "application/json").json(json);
            }
            let resp = self.http.send_bounded(req, retry_idempotent).await?;
            if resp.status == StatusCode::UNAUTHORIZED && attempt == 0 {
                token = self
                    .auth
                    .refresh_after_unauthorized(&self.http, &token)
                    .await?;
                continue;
            }
            return Ok(resp);
        }
        unreachable!("loop returns within two attempts")
    }

    async fn get_query_results(
        &self,
        job_project: &str,
        job_id: &str,
        location: Option<&str>,
        page_token: Option<&str>,
        max_results: Option<usize>,
    ) -> Result<BqQueryResponse> {
        let proj = encode_path_segment(job_project)?;
        let jid = encode_path_segment(job_id)?;
        let mut qs: Vec<String> = Vec::new();
        if let Some(loc) = location.and_then(|s| clean_opt(Some(s))) {
            qs.push(format!("location={}", encode_query_value(loc)));
        }
        if let Some(pt) = page_token.and_then(|s| clean_opt(Some(s))) {
            qs.push(format!("pageToken={}", encode_query_value(pt)));
        }
        if let Some(mr) = max_results {
            qs.push(format!("maxResults={mr}"));
        }
        let path = if qs.is_empty() {
            format!("/bigquery/v2/projects/{proj}/queries/{jid}")
        } else {
            format!("/bigquery/v2/projects/{proj}/queries/{jid}?{}", qs.join("&"))
        };
        let url = self.http.url(&path);
        let resp = self.send_authed(Method::GET, &url, None, true).await?;
        check_bq_http_status(&resp, "BigQuery getQueryResults failed")?;
        let parsed: BqQueryResponse = resp.json()?;
        check_bq_response_errors(&parsed.errors)?;
        Ok(parsed)
    }

    fn arm_job_cancel(
        &self,
        job_project: &str,
        job_id: &str,
        job_location: Option<&str>,
    ) -> (Arc<AtomicBool>, AsyncCancelGuard) {
        let done_flag = Arc::new(AtomicBool::new(false));
        {
            self.active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    job_id.to_string(),
                    ActiveBqJob {
                        project_id: job_project.to_string(),
                        location: job_location.map(str::to_string),
                        done_flag: done_flag.clone(),
                    },
                );
        }
        let http = self.http.clone();
        let auth = self.auth.clone();
        let active_queries = self.active_queries.clone();
        let cancels_fired = self.cancels_fired.clone();
        let proj = job_project.to_string();
        let jid = job_id.to_string();
        let loc = job_location.map(str::to_string);
        let done = done_flag.clone();
        let guard = AsyncCancelGuard::new(move || async move {
            active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&jid);
            if !done.swap(true, Ordering::SeqCst) {
                send_bq_cancel(&http, &auth, &proj, &jid, loc.as_deref(), &cancels_fired).await;
            }
        });
        (done_flag, guard)
    }

    fn untrack_job(&self, job_id: &str, done_flag: &AtomicBool) {
        done_flag.store(true, Ordering::SeqCst);
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(job_id);
    }

    fn claim_job_cancel(&self, job_id: &str, done_flag: &AtomicBool) -> bool {
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(job_id);
        !done_flag.swap(true, Ordering::SeqCst)
    }
}

async fn send_bq_cancel(
    http: &MantaHttpClient,
    auth: &BigQueryAuth,
    project_id: &str,
    job_id: &str,
    location: Option<&str>,
    cancels_fired: &AtomicU64,
) {
    let (Ok(proj), Ok(jid)) = (encode_path_segment(project_id), encode_path_segment(job_id)) else {
        return;
    };
    cancels_fired.fetch_add(1, Ordering::SeqCst);
    let Ok(token) = auth.bearer_token(http).await else {
        return;
    };
    let path = match location.and_then(|s| clean_opt(Some(s))) {
        Some(loc) => format!(
            "/bigquery/v2/projects/{proj}/jobs/{jid}/cancel?location={}",
            encode_query_value(loc)
        ),
        None => format!("/bigquery/v2/projects/{proj}/jobs/{jid}/cancel"),
    };
    let url = http.url(&path);
    let req = http
        .client()
        .post(&url)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, CLIENT_USER_AGENT)
        .bearer_auth(token);
    let _ = http.send_bounded(req, false).await;
}

// ============================================================================
// Authentication (Service Account JWT, Google ADC, Google OAuth PKCE)
// ============================================================================

struct CachedBearerToken {
    token: String,
    expires_at: i64,
}

impl fmt::Debug for CachedBearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedBearerToken")
            .field("token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

struct ServiceAccountCreds {
    client_email: String,
    private_key: String,
    token_uri: String,
}

impl fmt::Debug for ServiceAccountCreds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceAccountCreds")
            .field("client_email", &self.client_email)
            .field("private_key", &"<redacted>")
            .field("token_uri", &self.token_uri)
            .finish()
    }
}

struct AuthorizedUserCreds {
    client_id: String,
    client_secret: String,
    refresh_token: String,
    token_uri: String,
}

impl fmt::Debug for AuthorizedUserCreds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizedUserCreds")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("token_uri", &self.token_uri)
            .finish()
    }
}

enum BigQueryAuth {
    ServiceAccount {
        creds: ServiceAccountCreds,
        cached: tokio::sync::Mutex<Option<CachedBearerToken>>,
    },
    AuthorizedUser {
        creds: AuthorizedUserCreds,
        cached: tokio::sync::Mutex<Option<CachedBearerToken>>,
    },
    GcloudCli {
        program: String,
        cached: tokio::sync::Mutex<Option<CachedBearerToken>>,
    },
    OAuthPkce {
        session: Arc<OAuthSession>,
        provider: OAuthProviderConfig,
    },
}

impl fmt::Debug for BigQueryAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServiceAccount { creds, .. } => f
                .debug_struct("ServiceAccount")
                .field("creds", creds)
                .field("cached", &"<redacted>")
                .finish(),
            Self::AuthorizedUser { creds, .. } => f
                .debug_struct("AuthorizedUser")
                .field("creds", creds)
                .field("cached", &"<redacted>")
                .finish(),
            Self::GcloudCli { program, .. } => f
                .debug_struct("GcloudCli")
                .field("program", program)
                .field("cached", &"<redacted>")
                .finish(),
            Self::OAuthPkce { provider, .. } => f
                .debug_struct("OAuthPkce")
                .field("provider", provider)
                .field("session", &"<redacted>")
                .finish(),
        }
    }
}

#[derive(Deserialize)]
struct RawGoogleCredentialFile {
    #[serde(rename = "type", default)]
    cred_type: Option<String>,
    #[serde(default)]
    client_email: Option<String>,
    #[serde(default)]
    private_key: Option<String>,
    #[serde(default)]
    token_uri: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct GoogleTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

impl BigQueryAuth {
    async fn resolve(
        opts: &ExtractedBigQueryOptions,
        secrets: &ResolvedSecrets,
        token_persist: Option<TokenPersistFn>,
        overrides: &ConnectOverrides<'_>,
    ) -> Result<Self> {
        match opts.auth_mode {
            BigQueryAuthMode::ServiceAccountJson => {
                let raw_json = if let Some(inline) = clean_opt(secrets.service_account_json.as_deref()) {
                    inline.to_string()
                } else if let Some(path) = opts.service_account_path.as_deref() {
                    read_file_bounded(path, MAX_CREDENTIAL_FILE_BYTES).await?
                } else {
                    return Err(MantaError::Auth(
                        "BigQuery Service Account JSON auth requires `service_account_json` secret or `service_account_path`"
                            .into(),
                    ));
                };
                let creds = parse_service_account_json(&raw_json, overrides.token_uri)?;
                Ok(Self::ServiceAccount {
                    creds,
                    cached: tokio::sync::Mutex::new(None),
                })
            }
            BigQueryAuthMode::GoogleAdc => {
                Self::resolve_google_adc(overrides).await
            }
            BigQueryAuthMode::OAuthPkce => {
                let mut provider = OAuthProviderConfig::bigquery(
                    opts.oauth_client_id.as_deref(),
                    secrets.client_secret.as_deref(),
                )?;
                if let Some(tok_ovr) = overrides.token_uri {
                    validate_endpoint_url(tok_ovr)?;
                    provider.token_url = tok_ovr.to_string();
                }
                let session = Arc::new(OAuthSession::from_secrets(secrets, token_persist)?);
                Ok(Self::OAuthPkce { session, provider })
            }
        }
    }

    async fn resolve_google_adc(overrides: &ConnectOverrides<'_>) -> Result<Self> {
        // Explicit test override path (avoids mutating process env in parallel unit tests).
        if let Some(adc_path) = overrides.adc_path {
            return match read_file_bounded_optional(adc_path, MAX_CREDENTIAL_FILE_BYTES).await? {
                Some(raw) => parse_adc_json(&raw, overrides.token_uri),
                None => Ok(Self::GcloudCli {
                    program: overrides.gcloud_program.unwrap_or("gcloud").to_string(),
                    cached: tokio::sync::Mutex::new(None),
                }),
            };
        }

        // Standard Google ADC resolution:
        // 1. GOOGLE_APPLICATION_CREDENTIALS env var (ignoring empty/whitespace string)
        if let Ok(env_val) = std::env::var("GOOGLE_APPLICATION_CREDENTIALS") {
            let trimmed = env_val.trim();
            if !trimmed.is_empty() {
                let raw = read_file_bounded(Path::new(trimmed), MAX_CREDENTIAL_FILE_BYTES).await?;
                return parse_adc_json(&raw, overrides.token_uri);
            }
        }

        // 2. Well-known gcloud ADC path (~/.config/gcloud/application_default_credentials.json
        //    on Unix, %APPDATA%/gcloud/application_default_credentials.json on Windows).
        if let Some(default_path) = default_gcloud_adc_path()
            && let Some(raw) =
                read_file_bounded_optional(&default_path, MAX_CREDENTIAL_FILE_BYTES).await?
        {
            return parse_adc_json(&raw, overrides.token_uri);
        }

        // 3. Fallback: `gcloud auth print-access-token` CLI subprocess.
        Ok(Self::GcloudCli {
            program: overrides.gcloud_program.unwrap_or("gcloud").to_string(),
            cached: tokio::sync::Mutex::new(None),
        })
    }

    async fn bearer_token(&self, http: &MantaHttpClient) -> Result<String> {
        match self {
            Self::ServiceAccount { creds, cached } => {
                let mut guard = cached.lock().await;
                if let Some(c) = guard.as_ref()
                    && is_cached_token_fresh(c)
                {
                    return Ok(c.token.clone());
                }
                let fresh = exchange_service_account_token(http, creds).await?;
                let tok = fresh.token.clone();
                *guard = Some(fresh);
                Ok(tok)
            }
            Self::AuthorizedUser { creds, cached } => {
                let mut guard = cached.lock().await;
                if let Some(c) = guard.as_ref()
                    && is_cached_token_fresh(c)
                {
                    return Ok(c.token.clone());
                }
                let fresh = exchange_authorized_user_token(http, creds).await?;
                let tok = fresh.token.clone();
                *guard = Some(fresh);
                Ok(tok)
            }
            Self::GcloudCli { program, cached } => {
                let mut guard = cached.lock().await;
                if let Some(c) = guard.as_ref()
                    && is_cached_token_fresh(c)
                {
                    return Ok(c.token.clone());
                }
                let fresh = fetch_gcloud_access_token(program).await?;
                let tok = fresh.token.clone();
                *guard = Some(fresh);
                Ok(tok)
            }
            Self::OAuthPkce { session, provider } => {
                session.valid_access_token(http, provider).await
            }
        }
    }

    async fn refresh_after_unauthorized(
        &self,
        http: &MantaHttpClient,
        failed_token: &str,
    ) -> Result<String> {
        match self {
            Self::ServiceAccount { creds, cached } => {
                let mut guard = cached.lock().await;
                if let Some(c) = guard.as_ref()
                    && c.token != failed_token
                    && is_cached_token_fresh(c)
                {
                    return Ok(c.token.clone());
                }
                *guard = None;
                let fresh = exchange_service_account_token(http, creds).await?;
                let tok = fresh.token.clone();
                *guard = Some(fresh);
                Ok(tok)
            }
            Self::AuthorizedUser { creds, cached } => {
                let mut guard = cached.lock().await;
                if let Some(c) = guard.as_ref()
                    && c.token != failed_token
                    && is_cached_token_fresh(c)
                {
                    return Ok(c.token.clone());
                }
                *guard = None;
                let fresh = exchange_authorized_user_token(http, creds).await?;
                let tok = fresh.token.clone();
                *guard = Some(fresh);
                Ok(tok)
            }
            Self::GcloudCli { program, cached } => {
                let mut guard = cached.lock().await;
                if let Some(c) = guard.as_ref()
                    && c.token != failed_token
                    && is_cached_token_fresh(c)
                {
                    return Ok(c.token.clone());
                }
                *guard = None;
                let fresh = fetch_gcloud_access_token(program).await?;
                let tok = fresh.token.clone();
                *guard = Some(fresh);
                Ok(tok)
            }
            Self::OAuthPkce { session, provider } => {
                session
                    .refresh_after_unauthorized(http, provider, failed_token)
                    .await
            }
        }
    }
}

fn is_cached_token_fresh(tok: &CachedBearerToken) -> bool {
    !tok.token.is_empty() && now_unix_secs().saturating_add(REFRESH_LEEWAY_SECS) < tok.expires_at
}

fn parse_service_account_json(
    raw: &str,
    token_uri_override: Option<&str>,
) -> Result<ServiceAccountCreds> {
    let parsed: RawGoogleCredentialFile = serde_json::from_str(raw).map_err(|_| {
        MantaError::Auth("Invalid Google Service Account JSON credential payload".into())
    })?;
    if let Some(kind) = clean_opt(parsed.cred_type.as_deref())
        && kind != "service_account"
    {
        return Err(MantaError::Auth(format!(
            "Expected Google credential type `service_account`, found `{kind}`"
        )));
    }
    let client_email = clean_opt(parsed.client_email.as_deref())
        .ok_or_else(|| {
            MantaError::Auth("Google Service Account JSON missing `client_email`".into())
        })?
        .to_string();
    let private_key = clean_opt(parsed.private_key.as_deref())
        .ok_or_else(|| {
            MantaError::Auth("Google Service Account JSON missing `private_key`".into())
        })?
        .to_string();
    let token_uri = resolve_credential_token_uri(parsed.token_uri.as_deref(), token_uri_override)?;

    Ok(ServiceAccountCreds {
        client_email,
        private_key,
        token_uri,
    })
}

fn parse_adc_json(raw: &str, token_uri_override: Option<&str>) -> Result<BigQueryAuth> {
    let parsed: RawGoogleCredentialFile = serde_json::from_str(raw)
        .map_err(|_| MantaError::Auth("Invalid Google ADC JSON credential file".into()))?;
    let cred_type = clean_opt(parsed.cred_type.as_deref()).ok_or_else(|| {
        MantaError::Auth("Google ADC credential file missing `type` field".into())
    })?;
    match cred_type {
        "service_account" => {
            let creds = parse_service_account_json(raw, token_uri_override)?;
            Ok(BigQueryAuth::ServiceAccount {
                creds,
                cached: tokio::sync::Mutex::new(None),
            })
        }
        "authorized_user" => {
            let client_id = clean_opt(parsed.client_id.as_deref())
                .ok_or_else(|| {
                    MantaError::Auth("Google ADC authorized_user JSON missing `client_id`".into())
                })?
                .to_string();
            let client_secret = clean_opt(parsed.client_secret.as_deref())
                .ok_or_else(|| {
                    MantaError::Auth(
                        "Google ADC authorized_user JSON missing `client_secret`".into(),
                    )
                })?
                .to_string();
            let refresh_token = clean_opt(parsed.refresh_token.as_deref())
                .ok_or_else(|| {
                    MantaError::Auth(
                        "Google ADC authorized_user JSON missing `refresh_token`".into(),
                    )
                })?
                .to_string();
            let token_uri =
                resolve_credential_token_uri(parsed.token_uri.as_deref(), token_uri_override)?;
            Ok(BigQueryAuth::AuthorizedUser {
                creds: AuthorizedUserCreds {
                    client_id,
                    client_secret,
                    refresh_token,
                    token_uri,
                },
                cached: tokio::sync::Mutex::new(None),
            })
        }
        other => Err(MantaError::Auth(format!(
            "Unsupported Google ADC credential type `{other}`; expected `service_account` or `authorized_user`"
        ))),
    }
}

fn resolve_credential_token_uri(
    json_token_uri: Option<&str>,
    override_uri: Option<&str>,
) -> Result<String> {
    if let Some(ovr) = override_uri.and_then(|s| clean_opt(Some(s))) {
        validate_endpoint_url(ovr)?;
        return Ok(ovr.to_string());
    }
    let uri = clean_opt(json_token_uri).unwrap_or(GOOGLE_TOKEN_URI);
    validate_google_token_uri(uri)?;
    Ok(uri.to_string())
}

/// Validates a `token_uri` read from untrusted Service Account / ADC credential JSON against
/// an HTTPS-only allowlist of trusted Google OAuth token hosts (preventing SSRF and credential
/// exfiltration to attacker-controlled, loopback, or cloud-metadata endpoints).
fn validate_google_token_uri(url: &str) -> Result<()> {
    validate_endpoint_url(url)?;
    let parsed = Url::parse(url)
        .map_err(|e| MantaError::Auth(format!("Invalid Google OAuth `token_uri`: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(MantaError::Auth(
            "Google credential `token_uri` must use `https://`".into(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(MantaError::Auth(
            "Google credential `token_uri` cannot contain embedded userinfo".into(),
        ));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| MantaError::Auth("Google credential `token_uri` missing host".into()))?;
    let host_lower = host.to_ascii_lowercase();
    let unbracketed = host_lower.trim_start_matches('[').trim_end_matches(']');
    if unbracketed.parse::<IpAddr>().is_ok() || is_loopback_host(unbracketed) {
        return Err(MantaError::Auth(
            "Google credential `token_uri` cannot target IP literals or loopback hosts".into(),
        ));
    }
    let allowed = matches!(
        host_lower.as_str(),
        "oauth2.googleapis.com" | "accounts.google.com" | "sts.googleapis.com"
    ) || host_lower
        .strip_suffix(".googleapis.com")
        .is_some_and(|prefix| {
            !prefix.is_empty()
                && !prefix.starts_with('.')
                && !prefix.ends_with('.')
                && !prefix.starts_with('-')
                && !prefix.ends_with('-')
                && !prefix.contains("..")
                && prefix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.'))
        });
    if !allowed {
        return Err(MantaError::Auth(format!(
            "Google credential `token_uri` host `{host}` is not an allowed Google OAuth token endpoint"
        )));
    }
    Ok(())
}

async fn exchange_service_account_token(
    http: &MantaHttpClient,
    creds: &ServiceAccountCreds,
) -> Result<CachedBearerToken> {
    let now = now_unix_secs();
    let claims = serde_json::json!({
        "iss": creds.client_email,
        "scope": BIGQUERY_OAUTH_SCOPE,
        "aud": creds.token_uri,
        "iat": now,
        "exp": now.saturating_add(SA_JWT_TTL_SECS),
    });
    let jwt = sign_rs256_jwt(&creds.private_key, &claims)?;
    let form = [
        ("grant_type", JWT_BEARER_GRANT_TYPE),
        ("assertion", jwt.as_str()),
    ];
    post_google_token_form(http, &creds.token_uri, &form).await
}

async fn exchange_authorized_user_token(
    http: &MantaHttpClient,
    creds: &AuthorizedUserCreds,
) -> Result<CachedBearerToken> {
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", creds.client_id.as_str()),
        ("client_secret", creds.client_secret.as_str()),
        ("refresh_token", creds.refresh_token.as_str()),
    ];
    post_google_token_form(http, &creds.token_uri, &form).await
}

async fn post_google_token_form(
    http: &MantaHttpClient,
    token_uri: &str,
    form: &[(&str, &str)],
) -> Result<CachedBearerToken> {
    validate_endpoint_url(token_uri)?;
    let req = http
        .client()
        .post(token_uri)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, CLIENT_USER_AGENT)
        .form(form);
    let resp = http.send_bounded(req, false).await?;
    if !resp.is_success() {
        if let Ok(parsed) = resp.json::<GoogleTokenResponse>()
            && let Some(err) = clean_opt(parsed.error.as_deref())
        {
            let desc = clean_opt(parsed.error_description.as_deref());
            return Err(match desc {
                Some(d) => MantaError::Auth(format!(
                    "Google OAuth token exchange failed ({}): {}",
                    sanitize_snippet(err),
                    sanitize_snippet(d)
                )),
                None => MantaError::Auth(format!(
                    "Google OAuth token exchange failed ({})",
                    sanitize_snippet(err)
                )),
            });
        }
        return Err(MantaError::Auth(format!(
            "Google OAuth token endpoint returned HTTP {}",
            resp.status.as_u16()
        )));
    }
    let parsed: GoogleTokenResponse = resp.json()?;
    let token = parsed
        .access_token
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            MantaError::Auth("Google OAuth token response missing `access_token`".into())
        })?;
    let ttl = i64::try_from(parsed.expires_in.unwrap_or(DEFAULT_TOKEN_EXPIRES_IN_SECS))
        .unwrap_or(SA_JWT_TTL_SECS);
    Ok(CachedBearerToken {
        token,
        expires_at: now_unix_secs().saturating_add(ttl),
    })
}

async fn fetch_gcloud_access_token(program: &str) -> Result<CachedBearerToken> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(["auth", "print-access-token"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(GCLOUD_CMD_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            MantaError::Auth("`gcloud auth print-access-token` timed out after 15s".into())
        })?
        .map_err(|e| {
            MantaError::Auth(format!(
                "No Google ADC credentials found and `gcloud auth print-access-token` failed to launch: {e}"
            ))
        })?;

    if !output.status.success() {
        let stderr = sanitize_snippet(&String::from_utf8_lossy(&output.stderr));
        return Err(MantaError::Auth(if stderr.is_empty() {
            "`gcloud auth print-access-token` exited with an error — run `gcloud auth application-default login`".into()
        } else {
            format!("`gcloud auth print-access-token` failed: {stderr}")
        }));
    }

    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if token.is_empty() || token.bytes().any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace()) {
        return Err(MantaError::Auth(
            "`gcloud auth print-access-token` returned an empty or malformed token".into(),
        ));
    }
    Ok(CachedBearerToken {
        token,
        expires_at: now_unix_secs().saturating_add(GCLOUD_TOKEN_CACHE_TTL_SECS),
    })
}

fn default_gcloud_adc_path() -> Option<PathBuf> {
    if let Ok(cfg_dir) = std::env::var("CLOUDSDK_CONFIG") {
        let trimmed = cfg_dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("application_default_credentials.json"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join("gcloud")
                        .join("application_default_credentials.json"),
                );
            }
        }
        dirs::config_dir().map(|d| d.join("gcloud").join("application_default_credentials.json"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        dirs::home_dir().map(|h| {
            h.join(".config")
                .join("gcloud")
                .join("application_default_credentials.json")
        })
    }
}

async fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<String> {
    let file = tokio::fs::File::open(path).await.map_err(|e| {
        MantaError::Auth(format!(
            "Failed to open Google credential file `{}`: {e}",
            path.display()
        ))
    })?;
    let mut buf = Vec::new();
    let mut limited = file.take((max_bytes as u64).saturating_add(1));
    limited.read_to_end(&mut buf).await.map_err(|e| {
        MantaError::Auth(format!(
            "Failed to read Google credential file `{}`: {e}",
            path.display()
        ))
    })?;
    if buf.len() > max_bytes {
        return Err(MantaError::Auth(format!(
            "Google credential file `{}` exceeds {} byte limit",
            path.display(),
            max_bytes
        )));
    }
    String::from_utf8(buf).map_err(|_| {
        MantaError::Auth(format!(
            "Google credential file `{}` is not valid UTF-8",
            path.display()
        ))
    })
}

async fn read_file_bounded_optional(path: &Path, max_bytes: usize) -> Result<Option<String>> {
    match tokio::fs::File::open(path).await {
        Ok(file) => {
            let mut buf = Vec::new();
            let mut limited = file.take((max_bytes as u64).saturating_add(1));
            limited.read_to_end(&mut buf).await.map_err(|e| {
                MantaError::Auth(format!(
                    "Failed to read Google ADC file `{}`: {e}",
                    path.display()
                ))
            })?;
            if buf.len() > max_bytes {
                return Err(MantaError::Auth(format!(
                    "Google ADC file `{}` exceeds {} byte limit",
                    path.display(),
                    max_bytes
                )));
            }
            let s = String::from_utf8(buf).map_err(|_| {
                MantaError::Auth(format!(
                    "Google ADC file `{}` is not valid UTF-8",
                    path.display()
                ))
            })?;
            Ok(Some(s))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(MantaError::Auth(format!(
            "Failed to open Google ADC file `{}`: {e}",
            path.display()
        ))),
    }
}

// ============================================================================
// BigQuery REST v2 Wire Types & Value Decoding
// ============================================================================

#[derive(Debug, Deserialize)]
struct BqErrorEnvelope {
    error: Option<BqErrorBody>,
}

#[derive(Debug, Deserialize)]
struct BqErrorBody {
    #[serde(default)]
    code: Option<u16>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    errors: Vec<BqErrorProto>,
}

#[derive(Debug, Clone, Deserialize)]
struct BqErrorProto {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqDatasetListResponse {
    #[serde(default)]
    datasets: Vec<BqDatasetItem>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqDatasetItem {
    dataset_reference: BqDatasetReference,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqDatasetReference {
    #[serde(default)]
    dataset_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqTableListResponse {
    #[serde(default)]
    tables: Vec<BqTableListItem>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqTableListItem {
    table_reference: BqTableReference,
    #[serde(rename = "type", default)]
    table_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqTableReference {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    dataset_id: Option<String>,
    #[serde(default)]
    table_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqTableResource {
    #[serde(rename = "type", default)]
    table_type: Option<String>,
    #[serde(default)]
    num_rows: Option<String>,
    #[serde(default)]
    schema: Option<BqTableSchema>,
    #[serde(default)]
    view: Option<BqViewDefinition>,
    #[serde(default)]
    materialized_view: Option<BqViewDefinition>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqViewDefinition {
    #[serde(default)]
    query: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqTableSchema {
    #[serde(default)]
    fields: Vec<BqTableFieldSchema>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqTableFieldSchema {
    name: String,
    #[serde(rename = "type", default)]
    field_type: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    fields: Vec<BqTableFieldSchema>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqTableRow {
    #[serde(default)]
    f: Vec<BqTableCell>,
}

#[derive(Debug, Deserialize)]
struct BqTableCell {
    #[serde(default)]
    v: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqTableDataListResponse {
    #[serde(default)]
    total_rows: Option<String>,
    #[serde(default)]
    page_token: Option<String>,
    #[serde(default)]
    rows: Option<Vec<BqTableRow>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqJobReference {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    location: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqDmlStats {
    #[serde(default)]
    inserted_row_count: Option<String>,
    #[serde(default)]
    deleted_row_count: Option<String>,
    #[serde(default)]
    updated_row_count: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqQueryResponse {
    #[serde(default)]
    job_complete: bool,
    #[serde(default)]
    job_reference: Option<BqJobReference>,
    #[serde(default)]
    schema: Option<BqTableSchema>,
    #[serde(default)]
    rows: Option<Vec<BqTableRow>>,
    #[serde(default)]
    page_token: Option<String>,
    #[serde(default)]
    num_dml_affected_rows: Option<String>,
    #[serde(default)]
    dml_stats: Option<BqDmlStats>,
    #[serde(default)]
    errors: Vec<BqErrorProto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqJobResource {
    #[serde(default)]
    statistics: Option<BqJobStatistics>,
    #[serde(default)]
    status: Option<BqJobStatus>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqJobStatus {
    #[serde(default)]
    error_result: Option<BqErrorProto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqJobStatistics {
    #[serde(default)]
    total_bytes_processed: Option<String>,
    #[serde(default)]
    query: Option<BqQueryStatistics>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BqQueryStatistics {
    #[serde(default)]
    total_bytes_processed: Option<String>,
    #[serde(default)]
    statement_type: Option<String>,
    #[serde(default)]
    referenced_tables: Vec<BqTableReference>,
    #[serde(default)]
    query_plan: Vec<serde_json::Value>,
}

fn check_bq_http_status(resp: &HttpResponse, context: &str) -> Result<()> {
    if resp.is_success() {
        return Ok(());
    }
    let detail = extract_bq_error_detail(resp);
    if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(MantaError::Auth(format!(
            "{context} (HTTP {}): {detail}",
            resp.status.as_u16()
        )));
    }
    Err(MantaError::Driver(format!(
        "{context} (HTTP {}): {detail}",
        resp.status.as_u16()
    )))
}

fn extract_bq_error_detail(resp: &HttpResponse) -> String {
    if let Ok(env) = resp.json::<BqErrorEnvelope>()
        && let Some(err) = env.error
    {
        let reason = err
            .errors
            .first()
            .and_then(|e| clean_opt(e.reason.as_deref()))
            .or_else(|| clean_opt(err.status.as_deref()));
        let msg = clean_opt(err.message.as_deref())
            .or_else(|| err.errors.first().and_then(|e| clean_opt(e.message.as_deref())));
        return match (reason, msg, err.code) {
            (Some(r), Some(m), _) => format!("[{}] {}", sanitize_snippet(r), sanitize_snippet(m)),
            (None, Some(m), _) => sanitize_snippet(m),
            (Some(r), None, _) => sanitize_snippet(r),
            (None, None, Some(c)) => format!("error code {c}"),
            (None, None, None) => "empty error response".into(),
        };
    }
    let snippet = sanitize_snippet(&resp.text_lossy());
    if snippet.is_empty() {
        "empty error response".into()
    } else {
        snippet
    }
}

fn check_bq_response_errors(errors: &[BqErrorProto]) -> Result<()> {
    if let Some(first) = errors.first() {
        let msg = clean_opt(first.message.as_deref())
            .map(sanitize_snippet)
            .unwrap_or_else(|| "BigQuery job returned an error".into());
        if let Some(reason) = clean_opt(first.reason.as_deref()) {
            return Err(MantaError::Driver(format!(
                "BigQuery error [{}]: {msg}",
                sanitize_snippet(reason)
            )));
        }
        return Err(MantaError::Driver(format!("BigQuery error: {msg}")));
    }
    Ok(())
}

fn check_bq_job_status_error(status: &Option<BqJobStatus>) -> Result<()> {
    if let Some(err) = status.as_ref().and_then(|s| s.error_result.as_ref()) {
        let msg = clean_opt(err.message.as_deref())
            .map(sanitize_snippet)
            .unwrap_or_else(|| "BigQuery job failed".into());
        if let Some(reason) = clean_opt(err.reason.as_deref()) {
            return Err(MantaError::Driver(format!(
                "BigQuery job error [{}]: {msg}",
                sanitize_snippet(reason)
            )));
        }
        return Err(MantaError::Driver(format!("BigQuery job error: {msg}")));
    }
    Ok(())
}

fn is_tabledata_unsupported_error(resp: &HttpResponse) -> bool {
    let Ok(env) = resp.json::<BqErrorEnvelope>() else {
        return false;
    };
    let Some(err) = env.error else {
        return false;
    };
    let msg_lower = err
        .message
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let reason_lower = err
        .errors
        .first()
        .and_then(|e| e.reason.as_deref())
        .unwrap_or("")
        .to_ascii_lowercase();
    msg_lower.contains("cannot list a table of type")
        || msg_lower.contains("not supported")
        || msg_lower.contains("view")
        || msg_lower.contains("external")
        || reason_lower == "invalid"
}

fn parse_rows_affected(resp: &BqQueryResponse) -> u64 {
    if let Some(n) = resp
        .num_dml_affected_rows
        .as_deref()
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return n;
    }
    if let Some(stats) = resp.dml_stats.as_ref() {
        let ins = stats
            .inserted_row_count
            .as_deref()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let upd = stats
            .updated_row_count
            .as_deref()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let del = stats
            .deleted_row_count
            .as_deref()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        return ins.saturating_add(upd).saturating_add(del);
    }
    0
}

fn format_table_reference(tr: &BqTableReference) -> Option<String> {
    let parts: Vec<&str> = [
        tr.project_id.as_deref().and_then(|s| clean_opt(Some(s))),
        tr.dataset_id.as_deref().and_then(|s| clean_opt(Some(s))),
        tr.table_id.as_deref().and_then(|s| clean_opt(Some(s))),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join("."))
}

fn format_bq_field_type(field: &BqTableFieldSchema) -> String {
    let base = if field.field_type.eq_ignore_ascii_case("RECORD")
        || field.field_type.eq_ignore_ascii_case("STRUCT")
    {
        if field.fields.is_empty() {
            "STRUCT".to_string()
        } else {
            let inner: Vec<String> = field
                .fields
                .iter()
                .map(|sub| format!("{} {}", sub.name, format_bq_field_type(sub)))
                .collect();
            format!("STRUCT<{}>", inner.join(", "))
        }
    } else if field.field_type.is_empty() {
        "STRING".to_string()
    } else {
        field.field_type.to_ascii_uppercase()
    };

    if field
        .mode
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("REPEATED"))
    {
        format!("ARRAY<{base}>")
    } else {
        base
    }
}

fn fields_to_column_infos(fields: &[BqTableFieldSchema]) -> Vec<ColumnInfo> {
    fields
        .iter()
        .map(|f| ColumnInfo {
            name: f.name.clone(),
            data_type: format_bq_field_type(f),
            nullable: !f
                .mode
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("REQUIRED")),
            ..Default::default()
        })
        .collect()
}

fn decode_bq_row(fields: &[BqTableFieldSchema], row: BqTableRow) -> Vec<Value> {
    let mut cells = row.f.into_iter();
    fields
        .iter()
        .map(|field| {
            let cell = cells.next();
            decode_bq_cell(field, cell.as_ref().and_then(|c| c.v.as_ref()))
        })
        .collect()
}

fn append_bq_rows(
    fields: &[BqTableFieldSchema],
    raw_rows: Vec<BqTableRow>,
    limit: Option<usize>,
    out: &mut Vec<Vec<Value>>,
    truncated: &mut bool,
) {
    for raw in raw_rows {
        if let Some(lim) = limit
            && out.len() >= lim
        {
            *truncated = true;
            return;
        }
        out.push(decode_bq_row(fields, raw));
    }
}

async fn emit_bq_stream_rows(
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
    fields: &[BqTableFieldSchema],
    raw_rows: Vec<BqTableRow>,
    batch_size: usize,
    pending: &mut Vec<Vec<Value>>,
    sent: &mut u64,
) -> bool {
    for raw in raw_rows {
        pending.push(decode_bq_row(fields, raw));
        if pending.len() >= batch_size {
            let chunk = std::mem::replace(pending, Vec::with_capacity(batch_size.min(1024)));
            let n = chunk.len() as u64;
            if tx.send(ReadBatch::Rows(chunk)).await.is_err() {
                return false;
            }
            *sent += n;
        }
    }
    true
}

fn decode_bq_cell(field: &BqTableFieldSchema, raw: Option<&serde_json::Value>) -> Value {
    let Some(val) = raw else {
        return Value::Null;
    };
    if val.is_null() {
        return Value::Null;
    }

    if field
        .mode
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("REPEATED"))
    {
        return Value::Json(decode_bq_repeated_json(field, val));
    }

    match field.field_type.to_ascii_uppercase().as_str() {
        "RECORD" | "STRUCT" => Value::Json(decode_bq_record_json(field, val)),
        "JSON" => match val {
            serde_json::Value::String(s) => match serde_json::from_str::<serde_json::Value>(s) {
                Ok(parsed) => Value::Json(parsed),
                Err(_) => Value::Text(s.clone()),
            },
            other => Value::Json(other.clone()),
        },
        "INTEGER" | "INT64" => match val {
            serde_json::Value::String(s) => match s.trim().parse::<i64>() {
                Ok(n) => Value::Int(n),
                Err(_) => Value::Text(s.clone()),
            },
            serde_json::Value::Number(n) => match n.as_i64() {
                Some(i) => Value::Int(i),
                None => Value::Text(n.to_string()),
            },
            other => Value::Text(other.to_string()),
        },
        "FLOAT" | "FLOAT64" => match val {
            serde_json::Value::String(s) => match parse_bq_float(s) {
                Some(f) => Value::Float(f),
                None => Value::Text(s.clone()),
            },
            serde_json::Value::Number(n) => match n.as_f64() {
                Some(f) => Value::Float(f),
                None => Value::Text(n.to_string()),
            },
            other => Value::Text(other.to_string()),
        },
        "BOOLEAN" | "BOOL" => match val {
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::String(s) => {
                if s.eq_ignore_ascii_case("true") {
                    Value::Bool(true)
                } else if s.eq_ignore_ascii_case("false") {
                    Value::Bool(false)
                } else {
                    Value::Text(s.clone())
                }
            }
            other => Value::Text(other.to_string()),
        },
        "BYTES" => match val {
            serde_json::Value::String(s) => match decode_base64_standard(s) {
                Ok(bytes) => Value::Bytes(bytes),
                Err(_) => Value::Text(s.clone()),
            },
            other => Value::Text(other.to_string()),
        },
        "TIMESTAMP" => match val {
            serde_json::Value::String(s) => Value::Text(format_bq_timestamp(s)),
            serde_json::Value::Number(n) => Value::Text(format_bq_timestamp(&n.to_string())),
            other => Value::Text(other.to_string()),
        },
        _ => match val {
            serde_json::Value::String(s) => Value::Text(s.clone()),
            other => Value::Text(other.to_string()),
        },
    }
}

fn decode_bq_repeated_json(
    field: &BqTableFieldSchema,
    val: &serde_json::Value,
) -> serde_json::Value {
    let elem_field = BqTableFieldSchema {
        name: field.name.clone(),
        field_type: field.field_type.clone(),
        mode: None,
        fields: field.fields.clone(),
    };
    let Some(arr) = val.as_array() else {
        return val.clone();
    };
    let items: Vec<serde_json::Value> = arr
        .iter()
        .map(|entry| {
            // BigQuery REST v2 wraps each REPEATED element as `{ "v": <inner> }`.
            let inner = match entry.as_object() {
                Some(obj) if obj.len() == 1 && obj.contains_key("v") => obj.get("v"),
                _ => Some(entry),
            };
            decode_bq_nested_json(&elem_field, inner)
        })
        .collect();
    serde_json::Value::Array(items)
}

fn decode_bq_record_json(
    field: &BqTableFieldSchema,
    val: &serde_json::Value,
) -> serde_json::Value {
    let Some(obj) = val.as_object() else {
        return val.clone();
    };
    let Some(cells) = obj.get("f").and_then(|v| v.as_array()) else {
        return val.clone();
    };
    let mut map = serde_json::Map::with_capacity(field.fields.len());
    for (idx, sub_field) in field.fields.iter().enumerate() {
        let cell_v = cells
            .get(idx)
            .and_then(|c| c.as_object())
            .and_then(|c| c.get("v"));
        map.insert(
            sub_field.name.clone(),
            decode_bq_nested_json(sub_field, cell_v),
        );
    }
    serde_json::Value::Object(map)
}

fn decode_bq_nested_json(
    field: &BqTableFieldSchema,
    raw: Option<&serde_json::Value>,
) -> serde_json::Value {
    let Some(val) = raw else {
        return serde_json::Value::Null;
    };
    if val.is_null() {
        return serde_json::Value::Null;
    }
    if field
        .mode
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("REPEATED"))
    {
        return decode_bq_repeated_json(field, val);
    }
    match field.field_type.to_ascii_uppercase().as_str() {
        "RECORD" | "STRUCT" => decode_bq_record_json(field, val),
        "JSON" => match val {
            serde_json::Value::String(s) => {
                serde_json::from_str::<serde_json::Value>(s).unwrap_or_else(|_| val.clone())
            }
            other => other.clone(),
        },
        "INTEGER" | "INT64" => match val {
            serde_json::Value::String(s) => s
                .trim()
                .parse::<i64>()
                .map(|n| serde_json::Value::Number(n.into()))
                .unwrap_or_else(|_| val.clone()),
            other => other.clone(),
        },
        "FLOAT" | "FLOAT64" => match val {
            serde_json::Value::String(s) => parse_bq_float(s)
                .and_then(serde_json::Number::from_f64)
                .map(serde_json::Value::Number)
                .unwrap_or_else(|| val.clone()),
            other => other.clone(),
        },
        "BOOLEAN" | "BOOL" => match val {
            serde_json::Value::Bool(b) => serde_json::Value::Bool(*b),
            serde_json::Value::String(s) if s.eq_ignore_ascii_case("true") => {
                serde_json::Value::Bool(true)
            }
            serde_json::Value::String(s) if s.eq_ignore_ascii_case("false") => {
                serde_json::Value::Bool(false)
            }
            other => other.clone(),
        },
        "TIMESTAMP" => match val {
            serde_json::Value::String(s) => serde_json::Value::String(format_bq_timestamp(s)),
            serde_json::Value::Number(n) => {
                serde_json::Value::String(format_bq_timestamp(&n.to_string()))
            }
            other => other.clone(),
        },
        _ => val.clone(),
    }
}

fn parse_bq_float(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("nan") {
        return Some(f64::NAN);
    }
    if trimmed.eq_ignore_ascii_case("infinity") || trimmed.eq_ignore_ascii_case("+infinity") {
        return Some(f64::INFINITY);
    }
    if trimmed.eq_ignore_ascii_case("-infinity") {
        return Some(f64::NEG_INFINITY);
    }
    trimmed.parse::<f64>().ok()
}

/// Decodes a BigQuery REST v2 numeric epoch-seconds timestamp (including scientific notation
/// such as `"1.7040672E9"` or fixed-point `"1704067200.123456"`) into an ISO-8601 UTC string,
/// returning `raw` unchanged if it is already formatted or not a finite numeric epoch.
fn format_bq_timestamp(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some((whole_secs, micros)) = parse_decimal_epoch_to_secs_micros(trimmed) else {
        return raw.to_string();
    };
    let days = whole_secs.div_euclid(86_400);
    let secs_of_day = whole_secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let year_fmt = if year < 0 {
        format!("-{:04}", year.unsigned_abs())
    } else {
        format!("{year:04}")
    };

    if micros == 0 {
        format!("{year_fmt}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
    } else {
        let frac = format!("{micros:06}");
        let trimmed_frac = frac.trim_end_matches('0');
        format!(
            "{year_fmt}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{trimmed_frac}Z"
        )
    }
}

/// Parses an ASCII decimal/scientific string into `(whole_seconds, positive_micros_0_to_999999)`
/// using exact integer arithmetic (zero float precision drift on 16-digit epoch micros).
fn parse_decimal_epoch_to_secs_micros(s: &str) -> Option<(i64, u32)> {
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    if rest.is_empty() {
        return None;
    }

    let (mantissa, exp10): (&str, i32) = match rest.find(['e', 'E']) {
        Some(idx) => {
            let exp: i32 = rest[idx + 1..].parse().ok()?;
            (&rest[..idx], exp)
        }
        None => (rest, 0),
    };

    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((i, f)) => (i, f),
        None => (mantissa, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }

    let mut digits = Vec::with_capacity(int_part.len() + frac_part.len());
    digits.extend_from_slice(int_part.as_bytes());
    digits.extend_from_slice(frac_part.as_bytes());

    // Value = (digits as integer) * 10^(exp10 - frac_part.len()).
    // In microseconds: shift = exp10 - frac_part.len() + 6.
    let shift: i64 = (exp10 as i64) - (frac_part.len() as i64) + 6;
    if !(-64..=30).contains(&shift) {
        return None;
    }

    // Strip leading zeros to avoid unnecessary overflow.
    let first_nz = digits.iter().position(|&b| b != b'0');
    let Some(start) = first_nz else {
        return Some((0, 0));
    };
    let sig = &digits[start..];

    let total_micros: i128 = if shift >= 0 {
        let mut val: i128 = 0;
        for &b in sig {
            val = val.checked_mul(10)?.checked_add((b - b'0') as i128)?;
        }
        for _ in 0..shift {
            val = val.checked_mul(10)?;
        }
        val
    } else {
        let cut = (-shift) as usize;
        if cut >= sig.len() {
            // Sub-microsecond magnitude; round to nearest microsecond if exactly at boundary.
            if cut == sig.len() && sig[0] >= b'5' {
                1
            } else {
                0
            }
        } else {
            let keep = sig.len() - cut;
            let mut val: i128 = 0;
            for &b in &sig[..keep] {
                val = val.checked_mul(10)?.checked_add((b - b'0') as i128)?;
            }
            if sig[keep] >= b'5' {
                val = val.checked_add(1)?;
            }
            val
        }
    };

    let signed_micros = if neg { -total_micros } else { total_micros };
    let whole_secs = i64::try_from(signed_micros.div_euclid(1_000_000)).ok()?;
    let micros = u32::try_from(signed_micros.rem_euclid(1_000_000)).ok()?;
    // Guard against absurd dates outside reasonable range (±100,000 years).
    if !(-3_155_760_000_000..=3_155_760_000_000).contains(&whole_secs) {
        return None;
    }
    Some((whole_secs, micros))
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> (year, month, day)).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m, d)
}

fn decode_base64_standard(input: &str) -> std::result::Result<Vec<u8>, ()> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() % 4 == 1 {
        return Err(());
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    let mut saw_pad = false;
    for b in bytes {
        if b == b'=' {
            saw_pad = true;
            continue;
        }
        if saw_pad {
            return Err(());
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err(()),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

// ============================================================================
// Configuration, Endpoint, Path Encoding & SQL Helpers
// ============================================================================

fn extract_bigquery_options(cfg: &ConnectionConfig) -> Result<ExtractedBigQueryOptions> {
    match cfg.engine_options.as_ref() {
        Some(EngineOptions::BigQuery {
            project_id,
            location,
            auth_mode,
            service_account_path,
            oauth_client_id,
            max_bytes_billed,
        }) => {
            let clean_project = project_id.trim();
            validate_project_id(clean_project)?;
            Ok(ExtractedBigQueryOptions {
                project_id: clean_project.to_string(),
                location: clean_opt(location.as_deref()).map(str::to_string),
                auth_mode: *auth_mode,
                service_account_path: service_account_path
                    .as_ref()
                    .filter(|p| !p.as_os_str().is_empty())
                    .cloned(),
                oauth_client_id: clean_opt(oauth_client_id.as_deref()).map(str::to_string),
                max_bytes_billed: *max_bytes_billed,
            })
        }
        Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::Redshift { .. }
            | EngineOptions::TrinoPresto { .. }
            | EngineOptions::Druid { .. }
            | EngineOptions::Pinot { .. }
            | EngineOptions::Snowflake { .. }
            | EngineOptions::Databricks { .. }
            | EngineOptions::Athena { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        )
        | None => Err(MantaError::Connection(
            "BigQuery connection requires BigQuery engine options (`project_id`)".into(),
        )),
    }
}

fn validate_project_id(project_id: &str) -> Result<()> {
    if project_id.is_empty() || project_id.len() > 256 {
        return Err(MantaError::Connection(
            "BigQuery `project_id` must be 1..=256 characters".into(),
        ));
    }
    if project_id == "."
        || project_id == ".."
        || project_id.contains("..")
        || !project_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-'))
    {
        return Err(MantaError::Connection(
            "BigQuery `project_id` contains disallowed characters (expected `[A-Za-z0-9:._-]` without `..`)"
                .into(),
        ));
    }
    Ok(())
}

fn resolve_endpoint(
    cfg: &ConnectionConfig,
    base_url_override: Option<&str>,
) -> Result<ResolvedEndpoint> {
    if let Some(ovr) = base_url_override.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_endpoint_url(ovr, true);
    }

    let Some(host_ovr) = clean_opt(cfg.host.as_deref()) else {
        return Ok(ResolvedEndpoint {
            remote_host: DEFAULT_BIGQUERY_HOST.to_string(),
            remote_port: cfg.port.unwrap_or(DEFAULT_BIGQUERY_PORT),
            tls_enabled: true,
        });
    };

    if host_ovr.contains("://") {
        return parse_endpoint_url(host_ovr, false);
    }

    validate_host_override(host_ovr)?;
    let tls_enabled = cfg.tls.enabled;
    let default_port = if tls_enabled { 443 } else { 80 };
    Ok(ResolvedEndpoint {
        remote_host: host_ovr.to_string(),
        remote_port: cfg.port.unwrap_or(default_port),
        tls_enabled,
    })
}

fn parse_endpoint_url(raw: &str, loopback_http_only: bool) -> Result<ResolvedEndpoint> {
    let parsed = Url::parse(raw)
        .map_err(|e| MantaError::Connection(format!("invalid BigQuery endpoint URL: {e}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(MantaError::Connection(
            "BigQuery endpoint URL cannot contain embedded credentials".into(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(MantaError::Connection(
            "BigQuery endpoint URL cannot contain query or fragment".into(),
        ));
    }
    if parsed.path() != "/" && !parsed.path().is_empty() {
        return Err(MantaError::Connection(
            "BigQuery endpoint URL cannot contain a base path".into(),
        ));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| MantaError::Connection("BigQuery endpoint URL missing host".into()))?
        .to_string();
    let tls_enabled = match parsed.scheme() {
        "https" => true,
        "http" => {
            if loopback_http_only && !is_loopback_host(&host) {
                return Err(MantaError::Connection(
                    "non-HTTPS BigQuery base URL override is restricted to loopback hosts".into(),
                ));
            }
            false
        }
        _ => {
            return Err(MantaError::Connection(
                "BigQuery endpoint URL must use http or https".into(),
            ));
        }
    };
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if tls_enabled { 443 } else { 80 });
    Ok(ResolvedEndpoint {
        remote_host: host,
        remote_port: port,
        tls_enabled,
    })
}

fn validate_host_override(host: &str) -> Result<()> {
    if host.is_empty()
        || host.bytes().any(|b| {
            b < 0x20
                || b == 0x7f
                || b.is_ascii_whitespace()
                || matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#')
        })
    {
        return Err(MantaError::Connection(
            "BigQuery host override contains invalid characters".into(),
        ));
    }
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if host.contains(':') && unbracketed.parse::<IpAddr>().is_err() {
        return Err(MantaError::Connection(
            "BigQuery host override cannot contain a port or scheme".into(),
        ));
    }
    Ok(())
}

fn is_loopback_host(host: &str) -> bool {
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    unbracketed.eq_ignore_ascii_case("localhost")
        || unbracketed
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn encode_path_segment(seg: &str) -> Result<String> {
    if seg.is_empty() || seg.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MantaError::Driver(
            "BigQuery path segment cannot be empty or contain control characters".into(),
        ));
    }
    if seg == "." {
        return Ok("%2E".to_string());
    }
    if seg == ".." {
        return Ok("%2E%2E".to_string());
    }
    Ok(percent_encode_unreserved(seg))
}

fn encode_query_value(val: &str) -> String {
    percent_encode_unreserved(val)
}

fn percent_encode_unreserved(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn split_bq_object(
    default_project: &str,
    default_dataset: Option<&str>,
    raw_object: &str,
) -> Result<(String, String, String)> {
    let trimmed = raw_object.trim();
    if trimmed.is_empty() {
        return Err(MantaError::Driver("BigQuery table name cannot be empty".into()));
    }
    let parts = split_dot_parts_respecting_backticks(trimmed)?;
    match parts.as_slice() {
        [table] => {
            let ds = default_dataset.ok_or_else(|| {
                MantaError::Driver(
                    "BigQuery object requires a dataset (select a dataset or use `dataset.table`)"
                        .into(),
                )
            })?;
            Ok((
                default_project.to_string(),
                ds.to_string(),
                table.clone(),
            ))
        }
        [dataset, table] => Ok((
            default_project.to_string(),
            dataset.clone(),
            table.clone(),
        )),
        [project, dataset, table] => {
            validate_project_id(project)?;
            Ok((project.clone(), dataset.clone(), table.clone()))
        }
        _ => Err(MantaError::Driver(format!(
            "Invalid BigQuery object reference `{raw_object}` (expected `table`, `dataset.table`, or `project.dataset.table`)"
        ))),
    }
}

fn unwrap_outer_backticks(input: &str) -> Option<String> {
    let mut chars = input.chars().peekable();
    if chars.next() != Some('`') {
        return None;
    }
    let mut inner = String::new();
    while let Some(c) = chars.next() {
        if c == '`' {
            if chars.peek() == Some(&'`') {
                chars.next();
                inner.push('`');
            } else {
                return chars.peek().is_none().then_some(inner);
            }
        } else {
            inner.push(c);
        }
    }
    None
}

fn split_dot_parts_respecting_backticks(input: &str) -> Result<Vec<String>> {
    if let Some(inner) = unwrap_outer_backticks(input) {
        let mut parts = Vec::new();
        for seg in inner.split('.') {
            let s = seg.trim().to_string();
            if s.is_empty() {
                return Err(MantaError::Driver(format!(
                    "Invalid BigQuery object reference `{input}`: empty identifier segment"
                )));
            }
            parts.push(s);
        }
        return Ok(parts);
    }

    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_bt = false;
    let mut saw_content = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '`' => {
                saw_content = true;
                if in_bt && chars.peek() == Some(&'`') {
                    chars.next();
                    current.push('`');
                } else {
                    in_bt = !in_bt;
                }
            }
            '.' if !in_bt => {
                let s = current.trim().to_string();
                if s.is_empty() {
                    return Err(MantaError::Driver(format!(
                        "Invalid BigQuery object reference `{input}`: empty identifier segment"
                    )));
                }
                parts.push(s);
                current.clear();
                saw_content = false;
            }
            other => {
                if !other.is_whitespace() {
                    saw_content = true;
                }
                current.push(other);
            }
        }
    }
    if in_bt {
        return Err(MantaError::Driver(format!(
            "Invalid BigQuery object reference `{input}`: unclosed backtick"
        )));
    }
    let s = current.trim().to_string();
    if s.is_empty() || !saw_content {
        return Err(MantaError::Driver(format!(
            "Invalid BigQuery object reference `{input}`: empty identifier segment"
        )));
    }
    parts.push(s);
    Ok(parts)
}

fn quote_bq_target(project: &str, dataset: &str, table: &str) -> String {
    format!(
        "{}.{}.{}",
        quote_ident(EngineKind::BigQuery, project),
        quote_ident(EngineKind::BigQuery, dataset),
        quote_ident(EngineKind::BigQuery, table),
    )
}

fn build_bigquery_select_sql(
    project: &str,
    dataset: &str,
    table: &str,
    filter: Option<&str>,
    sort: &[SortSpec],
) -> String {
    let target = quote_bq_target(project, dataset, table);
    let mut sql = format!("SELECT * FROM {target}");
    if let Some(f) = clean_opt(filter) {
        sql.push_str(" WHERE (");
        sql.push_str(f);
        sql.push(')');
    }
    if !sort.is_empty() {
        let clauses: Vec<String> = sort
            .iter()
            .map(|s| {
                let dir = match s.direction {
                    SortDirection::Asc => "ASC",
                    SortDirection::Desc => "DESC",
                };
                format!("{} {dir}", quote_ident(EngineKind::BigQuery, &s.column))
            })
            .collect();
        sql.push_str(" ORDER BY ");
        sql.push_str(&clauses.join(", "));
    }
    sql
}

fn build_bigquery_page_sql(
    project: &str,
    dataset: &str,
    table: &str,
    req: &PageRequest,
) -> String {
    let mut sql = build_bigquery_select_sql(
        project,
        dataset,
        table,
        req.filter.as_deref(),
        &req.sort,
    );
    // Request limit + 1 rows so `truncated` accurately reflects whether a next page exists
    // without paying for a second `SELECT COUNT(*)` scan.
    let fetch_limit = if req.limit == 0 {
        0
    } else {
        req.limit.saturating_add(1)
    };
    let _ = write!(sql, " LIMIT {fetch_limit}");
    if req.offset > 0 {
        let _ = write!(sql, " OFFSET {}", req.offset);
    }
    sql
}

fn build_bigquery_batch_insert_sql(
    project: &str,
    dataset: &str,
    table: &str,
    columns: &[String],
    rows: &[&[Value]],
) -> Result<String> {
    if columns.is_empty() {
        return Err(MantaError::QueryRejected(
            "INSERT requires at least one column".into(),
        ));
    }
    let target = quote_bq_target(project, dataset, table);
    let col_list: Vec<String> = columns
        .iter()
        .map(|c| quote_ident(EngineKind::BigQuery, c))
        .collect();
    let mut sql = format!("INSERT INTO {target} ({}) VALUES ", col_list.join(", "));
    for (r_idx, row) in rows.iter().enumerate() {
        if row.len() != columns.len() {
            return Err(MantaError::QueryRejected(format!(
                "Row column count ({}) does not match target columns ({})",
                row.len(),
                columns.len()
            )));
        }
        if r_idx > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        for (c_idx, val) in row.iter().enumerate() {
            if c_idx > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&value_to_bq_literal(val)?);
        }
        sql.push(')');
    }
    Ok(sql)
}

fn value_to_bq_literal(val: &Value) -> Result<String> {
    match val {
        Value::Null => Ok("NULL".into()),
        Value::Bool(b) => Ok(if *b { "TRUE" } else { "FALSE" }.into()),
        Value::Int(i) => Ok(i.to_string()),
        Value::Float(f) => {
            if f.is_nan() {
                Ok("CAST('NaN' AS FLOAT64)".into())
            } else if *f == f64::INFINITY {
                Ok("CAST('Infinity' AS FLOAT64)".into())
            } else if *f == f64::NEG_INFINITY {
                Ok("CAST('-Infinity' AS FLOAT64)".into())
            } else {
                Ok(f.to_string())
            }
        }
        Value::Text(s) => {
            if s.contains('\0') {
                return Err(MantaError::QueryRejected(
                    "BigQuery string literal cannot contain NUL bytes".into(),
                ));
            }
            Ok(quote_bq_string_literal(s))
        }
        Value::Bytes(b) => {
            let mut out = String::with_capacity(b.len() * 4 + 3);
            out.push_str("b'");
            for byte in b {
                let _ = write!(out, "\\x{byte:02x}");
            }
            out.push('\'');
            Ok(out)
        }
        Value::Json(j) => {
            let s = j.to_string();
            if s.contains('\0') {
                return Err(MantaError::QueryRejected(
                    "BigQuery JSON literal cannot contain NUL bytes".into(),
                ));
            }
            Ok(format!("PARSE_JSON({})", quote_bq_string_literal(&s)))
        }
    }
}

fn quote_bq_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

fn map_bq_table_kind(raw: Option<&str>) -> String {
    match raw.map(str::trim).unwrap_or("").to_ascii_uppercase().as_str() {
        "VIEW" => "view".into(),
        "MATERIALIZED_VIEW" => "materialized_view".into(),
        "EXTERNAL" => "external_table".into(),
        "SNAPSHOT" => "snapshot".into(),
        "MODEL" => "model".into(),
        _ => "table".into(),
    }
}

fn parse_nullable_cell(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Text(s) => matches!(
            s.trim().to_ascii_uppercase().as_str(),
            "YES" | "TRUE" | "1" | "Y" | "NULLABLE"
        ),
        Value::Int(i) => *i != 0,
        _ => true,
    }
}

fn clean_opt(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn sanitize_snippet(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_ERROR_SNIPPET_CHARS {
        collapsed
    } else {
        let mut s: String = collapsed.chars().take(MAX_ERROR_SNIPPET_CHARS).collect();
        s.push('…');
        s
    }
}

// ============================================================================
// Unit & Loopback Mock-HTTP Protocol Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    use manta_core::connection::EnvTag;
    use manta_core::driver::{DriverRegistry, ImportedRow, OAuthTokenSet};
    use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaKeyPair, UnparsedPublicKey};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::register_builtin_drivers;

    const TEST_RSA_PKCS8_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDNmDQ60JWgAupK\n\
AKPNXEz0kVjeVV3E9I2l6utjR+bRE80ybWiLtSSRRWdKAjlIaRSSFE4xpDIkO4Ur\n\
ohzImJ3SkdVa6sTw+vT4XzumlAu9hSQrBw+krRrJMAf5T0sLp4lKjWMN8m2Rt02t\n\
aobdYrQvDsKECZPJvHoS95puupSK9p+NLnqYIi4URpm9W5r30+0oTqxV/TBsyTPs\n\
7xgjR+jQjWsC4yM0S9BvmYrIrtP0qArmWbtiQpcVPNJf/YhpUwgl2uLizf1KIezN\n\
gVRAHW4DZ1u6Lf/bU719GGLZZ6dbUnI86G+uTxzTxe65ZOZRiGYey0q8wKsj+Rme\n\
PrDR+8rnAgMBAAECggEAHMkqxvFdgcHmu+XLCX3a6INRRg/9yQ3Up151BrmSf8Od\n\
/2mCMc1zCUQGaj5VduX/k1R0fk7XFmufAbT5Ar0bm9f/X3Nvj64TjpMG7xPbcPWr\n\
UrryXcQ+89xdwXJwt3kFqAKT0+gVn0li/tzjdSvUvqH6ajJNFvnkvbMdVFObaLlO\n\
z/c1Y+p5EJk2p8ReR4fAE867rnctYzons8VcC0FFWbXX60XYzgrTG6HeIW02sfui\n\
t7x768Zed4H8vY8iyLPpuM6IUtHjpmVfGGkJtqHc9OEKiHy2XZY0E/OL7se99oOp\n\
H0YDGJmuVjL0sEOosgDQQAUEHB8Gjgcxz9jwbIxjAQKBgQD0BHAONODg98JcXJml\n\
IT34YpOnlFlGhmmGvI5PZR2954Rl18R9cLFPazVMxQfxStkoImSvUWANuLXg4RbH\n\
00yQy6VDN4JGsqMM+nnLTwZZVgDqHQOCBaTPOZXohahe8l2MT9bgRQqvJqrmKUlY\n\
quBxWfhLlOYTLLV4UF9vSOhnFwKBgQDXsMAPOtyAzlYPX46uTvDOSMbcqQJwar0c\n\
nn5AIgGHrK9AgY6TWpo/qk6LJXvOYBcRip6R+SmsA+hb+G6qfqBmezwQkOXB93Bv\n\
2Ci7Kz5DItq+IDM6XezubUHBdcr6yca1MEXxp2d/wgyrLeTYQxIh1IYak5FP9RhV\n\
5HMANeocsQKBgCGdSuJqHmBfQQMALpo0zhidW8HGCdZRRdAtwVzmjQZQEkkFRCgT\n\
khlip2D/82wl52xD8KLGDvlU7Jkh6MV2MiHwK7/qsaOTkCqFhqmfJTzBQDb/8C/F\n\
H0L8p830O5F4ybI+fVc/q40dQoWaQmRYhbqXrkCbLmaNziHY0Iy/+mPZAoGAHEiv\n\
Rs//LlzgaC+ttCnh5gshGLqI+Vjl56TZBWvwK2x3psvWeHg/Fe4tUo3dyFhNbh1x\n\
Yc78qfPxOm4/hNgKDKZIYBvAJUlfUytTXAf1qDQf3yK11QeQFEv7fXUG4xAmoIfu\n\
BBxhtB0sMB5ajgltjUYjN8T2HzgSsuC8O+DWDGECgYEA13FQ0lFJ5vLgiEYjUfvy\n\
UhnnaHwk0w3EijNKgBrV2U5gXUI41dcmjTUqOhV4IYkxfVDfhHbBeUC0ylJ3pFM7\n\
+i7mweADXn7F/e5yOFKnrqqu9GlLXqwV1XDYu0cjorGhPj5VVJqzR2CJH6ZlS8xm\n\
6WUA+VmxEghiQr2gOVpjo70=\n\
-----END PRIVATE KEY-----\n";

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
        body: Vec<u8>,
        delay: Duration,
    }

    impl MockHttpReply {
        fn json(status: &'static str, val: serde_json::Value) -> Self {
            Self {
                status,
                body: val.to_string().into_bytes(),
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
        while let Ok(n) = stream.read(&mut tmp).await {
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
        let head = String::from_utf8_lossy(&buf[..header_end]);
        let mut lines = head.lines();
        let first = lines.next()?;
        let mut parts = first.split_whitespace();
        let method = parts.next()?.to_string();
        let target = parts.next()?.to_string();
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let content_len = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        while buf.len() < header_end + content_len {
            let Ok(n) = stream.read(&mut tmp).await else {
                break;
            };
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let body =
            String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_len)])
                .into_owned();
        Some(RecordedRequest {
            method,
            target,
            headers,
            body,
        })
    }

    async fn spawn_mock_server<F>(
        handler: F,
    ) -> (
        String,
        Arc<Mutex<Vec<RecordedRequest>>>,
        tokio::task::JoinHandle<()>,
    )
    where
        F: Fn(&RecordedRequest) -> MockHttpReply + Send + Sync + 'static,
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
                let h = handler.clone();
                tokio::spawn(async move {
                    if let Some(req) = read_http_request(&mut sock).await {
                        let reply = h(&req);
                        rec.lock().unwrap().push(req);
                        if !reply.delay.is_zero() {
                            tokio::time::sleep(reply.delay).await;
                        }
                        let resp = format!(
                            "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            reply.status,
                            reply.body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                        let _ = sock.write_all(&reply.body).await;
                    }
                });
            }
        });
        (format!("http://127.0.0.1:{port}"), recorded, handle)
    }

    fn test_ssh() -> Arc<SshTunnelManager> {
        Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-bq-test-kh"),
        ))
    }

    fn sa_config(project_id: &str) -> (ConnectionConfig, ResolvedSecrets) {
        let mut cfg = ConnectionConfig::new("bq-test", EngineKind::BigQuery, EnvTag::Local);
        cfg.engine_options = Some(EngineOptions::BigQuery {
            project_id: project_id.into(),
            location: Some("US".into()),
            auth_mode: BigQueryAuthMode::ServiceAccountJson,
            service_account_path: None,
            oauth_client_id: None,
            max_bytes_billed: Some(1_073_741_824),
        });
        let sa_json = serde_json::json!({
            "type": "service_account",
            "client_email": "bq-bot@my-proj.iam.gserviceaccount.com",
            "private_key": TEST_RSA_PKCS8_PEM,
        });
        let secrets = ResolvedSecrets {
            service_account_json: Some(sa_json.to_string()),
            ..Default::default()
        };
        (cfg, secrets)
    }

    fn parse_form_body(body: &str) -> HashMap<String, String> {
        body.split('&')
            .filter_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                Some((percent_decode_form(k), percent_decode_form(v)))
            })
            .collect()
    }

    fn percent_decode_form(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                b'%' if i + 2 < bytes.len() => {
                    if let (Some(h), Some(l)) = (
                        (bytes[i + 1] as char).to_digit(16),
                        (bytes[i + 2] as char).to_digit(16),
                    ) {
                        out.push(((h << 4) | l) as u8);
                        i += 3;
                        continue;
                    }
                    out.push(bytes[i]);
                    i += 1;
                }
                b => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn bigquery_unfiltered_fetch_page_uses_free_tabledata_list_and_filtered_skips_count() {
        let (base_url, recorded, srv) = spawn_mock_server(|req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "sa-tok-1", "expires_in": 3600 }),
                );
            }
            if req.method == "GET"
                && req
                    .target
                    .starts_with("/bigquery/v2/projects/my-proj/datasets?maxResults=1")
            {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "GET"
                && req.target == "/bigquery/v2/projects/my-proj/datasets/analytics/tables/events"
            {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "type": "TABLE",
                        "numRows": "4200",
                        "schema": {
                            "fields": [
                                { "name": "id", "type": "INT64", "mode": "REQUIRED" },
                                { "name": "event_name", "type": "STRING", "mode": "NULLABLE" }
                            ]
                        }
                    }),
                );
            }
            if req.method == "GET"
                && req
                    .target
                    .starts_with("/bigquery/v2/projects/my-proj/datasets/analytics/tables/events/data")
            {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "totalRows": "4200",
                        "rows": [
                            { "f": [{ "v": "10" }, { "v": "signup" }] },
                            { "f": [{ "v": "11" }, { "v": "purchase" }] }
                        ]
                    }),
                );
            }
            if req.method == "POST" && req.target == "/bigquery/v2/projects/my-proj/queries" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": true,
                        "jobReference": { "projectId": "my-proj", "jobId": "job-filtered", "location": "US" },
                        "schema": {
                            "fields": [
                                { "name": "id", "type": "INT64", "mode": "REQUIRED" },
                                { "name": "event_name", "type": "STRING", "mode": "NULLABLE" }
                            ]
                        },
                        "rows": [
                            { "f": [{ "v": "11" }, { "v": "purchase" }] }
                        ]
                    }),
                );
            }
            MockHttpReply::json(
                "404 Not Found",
                serde_json::json!({ "error": { "code": 404, "message": "not found" } }),
            )
        })
        .await;

        let token_uri = format!("{base_url}/oauth2/token");
        let (cfg, secrets) = sa_config("my-proj");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // 1) Unfiltered, unsorted fetch_page -> FREE tables.get + tabledata.list, ZERO POST /queries
        let page = drv
            .fetch_page(
                "analytics",
                PageRequest {
                    object: "events".into(),
                    limit: 50,
                    offset: 10,
                    sort: Vec::new(),
                    filter: None,
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total_count, Some(4200));
        assert!(page.truncated);
        assert_eq!(page.rows.len(), 2);
        assert_eq!(
            page.rows[0],
            vec![Value::Int(10), Value::Text("signup".into())]
        );

        {
            let reqs = recorded.lock().unwrap();
            assert!(
                !reqs
                    .iter()
                    .any(|r| r.method == "POST" && r.target.ends_with("/queries")),
                "unfiltered fetch_page must NEVER call POST /queries: {reqs:?}"
            );
            assert!(
                reqs.iter().any(|r| {
                    r.method == "GET"
                        && r.target.contains("/tables/events/data")
                        && r.target.contains("startIndex=10")
                        && r.target.contains("maxResults=50")
                }),
                "expected tabledata.list call with startIndex=10&maxResults=50: {reqs:?}"
            );
        }

        // 2) Filtered/sorted fetch_page -> exactly ONE POST /queries (NO COUNT(*)) and total_count == None
        let filtered = drv
            .fetch_page(
                "analytics",
                PageRequest {
                    object: "events".into(),
                    limit: 25,
                    offset: 0,
                    sort: vec![SortSpec {
                        column: "id".into(),
                        direction: SortDirection::Desc,
                    }],
                    filter: Some("event_name = 'purchase'".into()),
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(filtered.total_count, None);
        assert_eq!(filtered.rows.len(), 1);
        assert_eq!(
            filtered.rows[0],
            vec![Value::Int(11), Value::Text("purchase".into())]
        );

        let query_posts: Vec<RecordedRequest> = recorded
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST" && r.target.ends_with("/queries"))
            .cloned()
            .collect();
        assert_eq!(
            query_posts.len(),
            1,
            "filtered fetch_page must skip COUNT(*) and only POST /queries once"
        );
        assert!(!query_posts[0].body.to_ascii_uppercase().contains("COUNT("));

        srv.abort();
    }

    #[tokio::test]
    async fn bigquery_explain_query_runs_dry_run_vs_query_plan_and_oauth_sends_client_secret() {
        let (base_url, recorded, srv) = spawn_mock_server(|req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "access_token": "oauth-fresh-token",
                        "refresh_token": "oauth-rotated-refresh",
                        "expires_in": 3600
                    }),
                );
            }
            if req.method == "GET"
                && req
                    .target
                    .starts_with("/bigquery/v2/projects/my-proj/datasets?maxResults=1")
            {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "POST" && req.target == "/bigquery/v2/projects/my-proj/jobs" {
                let body: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
                assert_eq!(body["configuration"]["dryRun"], true);
                assert_eq!(body["configuration"]["query"]["useLegacySql"], false);
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobReference": { "projectId": "my-proj", "location": "US" },
                        "statistics": {
                            "totalBytesProcessed": "987654321",
                            "query": {
                                "totalBytesProcessed": "987654321",
                                "statementType": "SELECT",
                                "referencedTables": [
                                    { "projectId": "my-proj", "datasetId": "analytics", "tableId": "events" }
                                ]
                            }
                        },
                        "status": { "state": "DONE" }
                    }),
                );
            }
            if req.method == "POST" && req.target == "/bigquery/v2/projects/my-proj/queries" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": true,
                        "jobReference": { "projectId": "my-proj", "jobId": "job-plan-1", "location": "US" },
                        "schema": { "fields": [{ "name": "n", "type": "INT64" }] },
                        "rows": [],
                        "totalBytesProcessed": "2048"
                    }),
                );
            }
            if req.method == "GET"
                && req
                    .target
                    .starts_with("/bigquery/v2/projects/my-proj/jobs/job-plan-1")
            {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobReference": { "projectId": "my-proj", "jobId": "job-plan-1", "location": "US" },
                        "statistics": {
                            "query": {
                                "totalBytesProcessed": "2048",
                                "statementType": "SELECT",
                                "referencedTables": [
                                    { "projectId": "my-proj", "datasetId": "analytics", "tableId": "events" }
                                ],
                                "queryPlan": [
                                    { "id": "0", "name": "S00: Input", "recordsRead": "100", "slotMs": "15" },
                                    { "id": "1", "name": "S01: Output", "recordsWritten": "1", "slotMs": "5" }
                                ]
                            }
                        },
                        "status": { "state": "DONE" }
                    }),
                );
            }
            MockHttpReply::json(
                "404 Not Found",
                serde_json::json!({ "error": { "code": 404, "message": "not found" } }),
            )
        })
        .await;

        let persisted: Arc<Mutex<Vec<OAuthTokenSet>>> = Arc::new(Mutex::new(Vec::new()));
        let persisted_cb = persisted.clone();
        let persist_fn: TokenPersistFn = Arc::new(move |tokens| {
            persisted_cb.lock().unwrap().push(tokens);
            Ok(())
        });

        let mut cfg = ConnectionConfig::new("bq-oauth", EngineKind::BigQuery, EnvTag::Local);
        cfg.engine_options = Some(EngineOptions::BigQuery {
            project_id: "my-proj".into(),
            location: Some("US".into()),
            auth_mode: BigQueryAuthMode::OAuthPkce,
            service_account_path: None,
            oauth_client_id: Some("google-desktop-cid.apps.googleusercontent.com".into()),
            max_bytes_billed: None,
        });
        let secrets = ResolvedSecrets {
            client_secret: Some("google-desktop-secret-xyz".into()),
            oauth_access_token: Some("expired-access".into()),
            oauth_refresh_token: Some("initial-refresh-tok".into()),
            oauth_expires_at: Some(1),
            ..Default::default()
        };

        let token_uri = format!("{base_url}/oauth2/token");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            Some(persist_fn),
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Verify Google OAuth refresh sent BOTH client_id AND client_secret + persisted rotated tokens
        {
            let reqs = recorded.lock().unwrap();
            let tok_req = reqs
                .iter()
                .find(|r| r.method == "POST" && r.target == "/oauth2/token")
                .expect("expected OAuth refresh POST");
            let form = parse_form_body(&tok_req.body);
            assert_eq!(
                form.get("client_id").map(String::as_str),
                Some("google-desktop-cid.apps.googleusercontent.com")
            );
            assert_eq!(
                form.get("client_secret").map(String::as_str),
                Some("google-desktop-secret-xyz")
            );
            assert_eq!(form.get("grant_type").map(String::as_str), Some("refresh_token"));
            assert_eq!(
                form.get("refresh_token").map(String::as_str),
                Some("initial-refresh-tok")
            );
        }
        {
            let saved = persisted.lock().unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].access_token, "oauth-fresh-token");
            assert_eq!(
                saved[0].refresh_token.as_deref(),
                Some("oauth-rotated-refresh")
            );
        }

        // 1) Non-read explain_query rejected locally before HTTP
        let before_count = recorded.lock().unwrap().len();
        let err = drv
            .explain_query("analytics", "DELETE FROM analytics.events WHERE true", false)
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::QueryRejected(_)), "got {err:?}");
        assert_eq!(recorded.lock().unwrap().len(), before_count);

        // 2) explain_query(analyze=false) -> dry_run
        let dry = drv
            .explain_query("analytics", "SELECT id FROM events", false)
            .await
            .unwrap()
            .expect("BigQuery explain_query returns Some");
        assert_eq!(dry.columns.len(), 1);
        assert_eq!(dry.columns[0].name, "bigquery_explain_json");
        assert_eq!(dry.columns[0].data_type, "JSON");
        let Value::Json(dry_json) = &dry.rows[0][0] else {
            panic!("expected Value::Json");
        };
        assert_eq!(dry_json["mode"], "dry_run");
        assert_eq!(dry_json["total_bytes_processed"], 987654321u64);
        assert_eq!(dry_json["statement_type"], "SELECT");
        assert_eq!(
            dry_json["referenced_tables"],
            serde_json::json!(["my-proj.analytics.events"])
        );
        assert_eq!(dry_json["stages"], serde_json::json!([]));

        // 3) explain_query(analyze=true) -> query_plan with stages
        let plan = drv
            .explain_query("analytics", "SELECT COUNT(*) AS n FROM events", true)
            .await
            .unwrap()
            .expect("BigQuery explain_query returns Some");
        assert_eq!(plan.columns[0].name, "bigquery_explain_json");
        let Value::Json(plan_json) = &plan.rows[0][0] else {
            panic!("expected Value::Json");
        };
        assert_eq!(plan_json["mode"], "query_plan");
        assert_eq!(plan_json["total_bytes_processed"], 2048u64);
        assert_eq!(plan_json["stages"].as_array().unwrap().len(), 2);

        srv.abort();
    }

    #[tokio::test]
    async fn bigquery_service_account_jwt_signature_caching_and_401_retry() {
        let token_calls = Arc::new(AtomicUsize::new(0));
        let query_calls = Arc::new(AtomicUsize::new(0));
        let tok_c = token_calls.clone();
        let q_c = query_calls.clone();

        let (base_url, recorded, srv) = spawn_mock_server(move |req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                let n = tok_c.fetch_add(1, Ordering::SeqCst) + 1;
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "access_token": format!("sa-token-{n}"),
                        "expires_in": 3600
                    }),
                );
            }
            if req.method == "GET" && req.target.contains("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "POST" && req.target.ends_with("/queries") {
                let n = q_c.fetch_add(1, Ordering::SeqCst);
                if n == 1 {
                    // Simulate expired/revoked bearer token on second query -> triggers 401 refresh!
                    return MockHttpReply::json(
                        "401 Unauthorized",
                        serde_json::json!({ "error": { "code": 401, "message": "Invalid Credentials" } }),
                    );
                }
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": true,
                        "schema": { "fields": [{ "name": "ok", "type": "INT64" }] },
                        "rows": [{ "f": [{ "v": "1" }] }]
                    }),
                );
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let dir = tempfile::tempdir().unwrap();
        let sa_path = dir.path().join("sa.json");
        let token_uri = format!("{base_url}/oauth2/token");
        std::fs::write(
            &sa_path,
            serde_json::json!({
                "type": "service_account",
                "client_email": "file-sa@my-proj.iam.gserviceaccount.com",
                "private_key": TEST_RSA_PKCS8_PEM,
                "token_uri": "https://oauth2.googleapis.com/token",
            })
            .to_string(),
        )
        .unwrap();

        let mut cfg = ConnectionConfig::new("bq-sa-file", EngineKind::BigQuery, EnvTag::Local);
        cfg.engine_options = Some(EngineOptions::BigQuery {
            project_id: "my-proj".into(),
            location: None,
            auth_mode: BigQueryAuthMode::ServiceAccountJson,
            service_account_path: Some(sa_path),
            oauth_client_id: None,
            max_bytes_billed: None,
        });

        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &ResolvedSecrets::default(),
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // First query reuses cached token from connect ping (no second token exchange).
        let r1 = drv.execute_read("", "SELECT 1 AS ok", None).await.unwrap();
        assert_eq!(r1.rows[0][0], Value::Int(1));
        assert_eq!(token_calls.load(Ordering::SeqCst), 1);

        // Second query hits 401 once, triggers refresh, retries with sa-token-2 and succeeds!
        let r2 = drv.execute_read("", "SELECT 1 AS ok", None).await.unwrap();
        assert_eq!(r2.rows[0][0], Value::Int(1));
        assert_eq!(token_calls.load(Ordering::SeqCst), 2);

        // Verify RS256 JWT assertion signature cryptographically against TEST_RSA_PKCS8_PEM public key.
        let reqs = recorded.lock().unwrap();
        let tok_req = reqs
            .iter()
            .find(|r| r.method == "POST" && r.target == "/oauth2/token")
            .unwrap();
        let form = parse_form_body(&tok_req.body);
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some(JWT_BEARER_GRANT_TYPE)
        );
        let jwt = form.get("assertion").unwrap();
        let jwt_parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(jwt_parts.len(), 3);
        let payload_bytes = decode_base64_standard(jwt_parts[1]).unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&payload_bytes).unwrap();
        assert_eq!(claims["iss"], "file-sa@my-proj.iam.gserviceaccount.com");
        assert_eq!(claims["scope"], BIGQUERY_OAUTH_SCOPE);
        assert_eq!(claims["aud"], token_uri);

        let mut pem_reader = TEST_RSA_PKCS8_PEM.as_bytes();
        let der = match rustls_pemfile::read_one(&mut pem_reader).unwrap().unwrap() {
            rustls_pemfile::Item::Pkcs8Key(k) => k,
            _ => panic!("expected pkcs8"),
        };
        let kp = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).unwrap();
        let pub_key = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, kp.public().as_ref());
        let sig = decode_base64_standard(jwt_parts[2]).unwrap();
        let signing_input = format!("{}.{}", jwt_parts[0], jwt_parts[1]);
        pub_key
            .verify(signing_input.as_bytes(), &sig)
            .expect("RS256 JWT signature must verify");

        // Verify retry carried fresh Bearer token.
        let last_query = reqs
            .iter()
            .rev()
            .find(|r| r.method == "POST" && r.target.ends_with("/queries"))
            .unwrap();
        assert_eq!(last_query.header("authorization"), Some("Bearer sa-token-2"));

        srv.abort();
    }

    #[tokio::test]
    async fn bigquery_google_adc_authorized_user_and_gcloud_fallback() {
        let (base_url, recorded, srv) = spawn_mock_server(|req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "adc-user-tok", "expires_in": 3600 }),
                );
            }
            if req.method == "GET" && req.target.contains("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let dir = tempfile::tempdir().unwrap();
        let adc_file = dir.path().join("adc.json");
        std::fs::write(
            &adc_file,
            serde_json::json!({
                "type": "authorized_user",
                "client_id": "adc-cid",
                "client_secret": "adc-csec",
                "refresh_token": "adc-ref-tok"
            })
            .to_string(),
        )
        .unwrap();

        let mut cfg = ConnectionConfig::new("bq-adc", EngineKind::BigQuery, EnvTag::Local);
        cfg.engine_options = Some(EngineOptions::BigQuery {
            project_id: "my-proj".into(),
            location: None,
            auth_mode: BigQueryAuthMode::GoogleAdc,
            service_account_path: None,
            oauth_client_id: None,
            max_bytes_billed: None,
        });

        let token_uri = format!("{base_url}/oauth2/token");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &ResolvedSecrets::default(),
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                adc_path: Some(&adc_file),
                gcloud_program: None,
            },
        )
        .await
        .unwrap();

        // Debug redaction check for AuthorizedUser ADC
        let dbg = format!("{drv:?}");
        assert!(!dbg.contains("adc-csec"));
        assert!(!dbg.contains("adc-ref-tok"));
        assert!(!dbg.contains("adc-user-tok"));

        {
            let reqs = recorded.lock().unwrap();
            let tok = reqs
                .iter()
                .find(|r| r.method == "POST" && r.target == "/oauth2/token")
                .unwrap();
            let form = parse_form_body(&tok.body);
            assert_eq!(form.get("grant_type").map(String::as_str), Some("refresh_token"));
            assert_eq!(form.get("client_id").map(String::as_str), Some("adc-cid"));
            assert_eq!(form.get("client_secret").map(String::as_str), Some("adc-csec"));
            assert_eq!(form.get("refresh_token").map(String::as_str), Some("adc-ref-tok"));
        }

        // Absent ADC file falls back to gcloud CLI subprocess.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let fake_gcloud = dir.path().join("fake-gcloud");
            std::fs::write(&fake_gcloud, "#!/bin/sh\necho gcloud-cli-token-999\n").unwrap();
            let mut perms = std::fs::metadata(&fake_gcloud).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fake_gcloud, perms).unwrap();

            let missing_adc = dir.path().join("does-not-exist.json");
            let drv2 = BigQueryDriver::connect_with_overrides(
                &cfg,
                &ResolvedSecrets::default(),
                test_ssh(),
                None,
                ConnectOverrides {
                    base_url: Some(&base_url),
                    token_uri: Some(&token_uri),
                    adc_path: Some(&missing_adc),
                    gcloud_program: Some(fake_gcloud.to_str().unwrap()),
                },
            )
            .await
            .unwrap();
            assert!(!format!("{drv2:?}").contains("gcloud-cli-token-999"));

            let reqs = recorded.lock().unwrap();
            let last_ping = reqs
                .iter()
                .rev()
                .find(|r| r.target.contains("/datasets?maxResults=1"))
                .unwrap();
            assert_eq!(
                last_ping.header("authorization"),
                Some("Bearer gcloud-cli-token-999")
            );
        }

        srv.abort();
    }

    #[tokio::test]
    async fn bigquery_async_polling_pagination_and_nested_value_decoding() {
        let poll_hits = Arc::new(AtomicUsize::new(0));
        let p_c = poll_hits.clone();

        let (base_url, recorded, srv) = spawn_mock_server(move |req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "tok", "expires_in": 3600 }),
                );
            }
            if req.method == "GET" && req.target.contains("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "POST" && req.target == "/bigquery/v2/projects/my-proj/queries" {
                // Async incomplete job -> must poll getQueryResults
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": false,
                        "jobReference": { "projectId": "my-proj", "jobId": "job-async-1", "location": "US" }
                    }),
                );
            }
            if req.method == "GET" && req.target.starts_with("/bigquery/v2/projects/my-proj/queries/job-async-1") {
                if req.target.contains("pageToken=page2") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "jobComplete": true,
                            "rows": [
                                {
                                    "f": [
                                        { "v": "2" },
                                        { "v": "Infinity" },
                                        { "v": "false" },
                                        { "v": null },
                                        { "v": "1704067200.123456" },
                                        { "v": "{\"k\":2}" },
                                        { "v": [] },
                                        { "v": { "f": [{ "v": "bob" }, { "v": "99" }] } }
                                    ]
                                }
                            ]
                        }),
                    );
                }
                let attempt = p_c.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "jobComplete": false,
                            "jobReference": { "projectId": "my-proj", "jobId": "job-async-1", "location": "US" }
                        }),
                    );
                }
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": true,
                        "pageToken": "page2",
                        "schema": {
                            "fields": [
                                { "name": "id", "type": "INT64", "mode": "REQUIRED" },
                                { "name": "score", "type": "FLOAT64", "mode": "NULLABLE" },
                                { "name": "active", "type": "BOOL", "mode": "NULLABLE" },
                                { "name": "raw_bytes", "type": "BYTES", "mode": "NULLABLE" },
                                { "name": "created_at", "type": "TIMESTAMP", "mode": "NULLABLE" },
                                { "name": "meta", "type": "JSON", "mode": "NULLABLE" },
                                { "name": "tags", "type": "STRING", "mode": "REPEATED" },
                                {
                                    "name": "profile",
                                    "type": "RECORD",
                                    "mode": "NULLABLE",
                                    "fields": [
                                        { "name": "name", "type": "STRING" },
                                        { "name": "age", "type": "INT64" }
                                    ]
                                }
                            ]
                        },
                        "rows": [
                            {
                                "f": [
                                    { "v": "1" },
                                    { "v": "3.25" },
                                    { "v": "true" },
                                    { "v": "aGVsbG8=" },
                                    { "v": "1.7040672E9" },
                                    { "v": "{\"k\":1}" },
                                    { "v": [{ "v": "rust" }, { "v": "bq" }] },
                                    { "v": { "f": [{ "v": "alice" }, { "v": "42" }] } }
                                ]
                            }
                        ]
                    }),
                );
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let token_uri = format!("{base_url}/oauth2/token");
        let (cfg, secrets) = sa_config("my-proj");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let res = drv
            .execute_read("analytics", "SELECT * FROM complex_tbl", None)
            .await
            .unwrap();
        assert_eq!(res.rows.len(), 2);
        assert_eq!(res.columns[6].data_type, "ARRAY<STRING>");
        assert_eq!(res.columns[7].data_type, "STRUCT<name STRING, age INT64>");
        assert_eq!(res.rows[0][0], Value::Int(1));
        assert_eq!(res.rows[0][1], Value::Float(3.25));
        assert_eq!(res.rows[0][2], Value::Bool(true));
        assert_eq!(res.rows[0][3], Value::Bytes(b"hello".to_vec()));
        assert_eq!(res.rows[0][4], Value::Text("2024-01-01T00:00:00Z".into()));
        assert_eq!(res.rows[0][5], Value::Json(serde_json::json!({ "k": 1 })));
        assert_eq!(
            res.rows[0][6],
            Value::Json(serde_json::json!(["rust", "bq"]))
        );
        assert_eq!(
            res.rows[0][7],
            Value::Json(serde_json::json!({ "name": "alice", "age": 42 }))
        );

        assert_eq!(res.rows[1][0], Value::Int(2));
        assert_eq!(res.rows[1][1], Value::Float(f64::INFINITY));
        assert_eq!(res.rows[1][2], Value::Bool(false));
        assert_eq!(res.rows[1][3], Value::Null);
        assert_eq!(
            res.rows[1][4],
            Value::Text("2024-01-01T00:00:00.123456Z".into())
        );
        assert_eq!(res.rows[1][6], Value::Json(serde_json::json!([])));
        assert_eq!(
            res.rows[1][7],
            Value::Json(serde_json::json!({ "name": "bob", "age": 99 }))
        );

        // Verify maximumBytesBilled and defaultDataset were sent in POST /queries.
        let reqs = recorded.lock().unwrap();
        let post = reqs
            .iter()
            .find(|r| r.method == "POST" && r.target.ends_with("/queries"))
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(&post.body).unwrap();
        assert_eq!(body["maximumBytesBilled"], "1073741824");
        assert_eq!(body["defaultDataset"]["datasetId"], "analytics");
        assert_eq!(body["location"], "US");

        srv.abort();
    }

    #[tokio::test]
    async fn bigquery_cancel_on_drop_and_close_dispatches_jobs_cancel() {
        let (base_url, recorded, srv) = spawn_mock_server(|req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "tok", "expires_in": 3600 }),
                );
            }
            if req.method == "GET" && req.target.contains("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "POST" && req.target == "/bigquery/v2/projects/my-proj/queries" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": false,
                        "jobReference": { "projectId": "my-proj", "jobId": "job-slow-9", "location": "EU" }
                    }),
                );
            }
            if req.method == "GET" && req.target.contains("/queries/job-slow-9") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": false,
                        "jobReference": { "projectId": "my-proj", "jobId": "job-slow-9", "location": "EU" }
                    }),
                )
                .with_delay(Duration::from_millis(200));
            }
            if req.method == "POST" && req.target.starts_with("/bigquery/v2/projects/my-proj/jobs/job-slow-9/cancel") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "kind": "bigquery#jobCancelResponse" }));
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let token_uri = format!("{base_url}/oauth2/token");
        let (cfg, secrets) = sa_config("my-proj");
        let drv = Arc::new(
            BigQueryDriver::connect_with_overrides(
                &cfg,
                &secrets,
                test_ssh(),
                None,
                ConnectOverrides {
                    base_url: Some(&base_url),
                    token_uri: Some(&token_uri),
                    ..Default::default()
                },
            )
            .await
            .unwrap(),
        );

        let drv_task = drv.clone();
        let fut = tokio::spawn(async move {
            let _ = drv_task.execute_read("analytics", "SELECT 1", None).await;
        });

        // Wait until the slow poll is in flight, then drop/abort the task.
        tokio::time::sleep(Duration::from_millis(80)).await;
        fut.abort();
        let _ = fut.await;

        // Wait briefly for the spawned AsyncCancelGuard cancel POST to land.
        for _ in 0..30 {
            if recorded
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.method == "POST" && r.target.contains("/jobs/job-slow-9/cancel"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        assert_eq!(drv.cancels_fired(), 1);
        assert!(recorded.lock().unwrap().iter().any(|r| {
            r.method == "POST"
                && r.target == "/bigquery/v2/projects/my-proj/jobs/job-slow-9/cancel?location=EU"
        }));

        drv.close().await.unwrap();
        let err = drv.execute_read("analytics", "SELECT 1", None).await.unwrap_err();
        assert!(matches!(err, MantaError::Connection(_)));

        srv.abort();
    }

    #[tokio::test]
    async fn bigquery_introspection_information_schema_and_tables_get_fallback() {
        let info_schema_fail = Arc::new(AtomicBool::new(false));
        let fail_flag = info_schema_fail.clone();

        let (base_url, _recorded, srv) = spawn_mock_server(move |req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "tok", "expires_in": 3600 }),
                );
            }
            if req.method == "GET" && req.target.ends_with("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "GET"
                && req.target == "/bigquery/v2/projects/my-proj/datasets?maxResults=1000"
            {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "datasets": [{ "datasetReference": { "datasetId": "analytics" } }],
                        "nextPageToken": "ds-p2"
                    }),
                );
            }
            if req.method == "GET" && req.target.contains("pageToken=ds-p2") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "datasets": [{ "datasetReference": { "datasetId": "warehouse" } }]
                    }),
                );
            }
            if req.method == "GET"
                && req.target == "/bigquery/v2/projects/my-proj/datasets/analytics/tables?maxResults=1000"
            {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "tables": [
                            { "tableReference": { "tableId": "events" }, "type": "TABLE" },
                            { "tableReference": { "tableId": "daily_v" }, "type": "VIEW" }
                        ]
                    }),
                );
            }
            if req.method == "POST" && req.target == "/bigquery/v2/projects/my-proj/queries" {
                if fail_flag.load(Ordering::SeqCst) {
                    return MockHttpReply::json(
                        "400 Bad Request",
                        serde_json::json!({ "error": { "code": 400, "message": "region mismatch" } }),
                    );
                }
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": true,
                        "schema": {
                            "fields": [
                                { "name": "table_name", "type": "STRING" },
                                { "name": "column_name", "type": "STRING" },
                                { "name": "data_type", "type": "STRING" },
                                { "name": "is_nullable", "type": "STRING" },
                                { "name": "column_default", "type": "STRING" }
                            ]
                        },
                        "rows": [
                            { "f": [{ "v": "events" }, { "v": "id" }, { "v": "INT64" }, { "v": "NO" }, { "v": null }] },
                            { "f": [{ "v": "daily_v" }, { "v": "day" }, { "v": "DATE" }, { "v": "YES" }, { "v": null }] }
                        ]
                    }),
                );
            }
            if req.method == "GET"
                && req.target == "/bigquery/v2/projects/my-proj/datasets/analytics/tables/events"
            {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "type": "TABLE",
                        "schema": { "fields": [{ "name": "id", "type": "INT64", "mode": "REQUIRED" }] }
                    }),
                );
            }
            if req.method == "GET"
                && req.target == "/bigquery/v2/projects/my-proj/datasets/analytics/tables/daily_v"
            {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "type": "VIEW",
                        "view": { "query": "SELECT DATE(ts) AS day FROM events" },
                        "schema": { "fields": [{ "name": "day", "type": "DATE", "mode": "NULLABLE" }] }
                    }),
                );
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let token_uri = format!("{base_url}/oauth2/token");
        let (cfg, secrets) = sa_config("my-proj");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let dbs = drv.list_databases().await.unwrap();
        assert_eq!(dbs, vec!["analytics", "warehouse"]);

        // Primary INFORMATION_SCHEMA.COLUMNS path
        let schema = drv.get_schema("analytics", None).await.unwrap();
        assert_eq!(schema.objects.len(), 2);
        assert_eq!(schema.objects[0].name, "events");
        assert_eq!(schema.objects[0].kind, "table");
        assert_eq!(schema.objects[0].columns[0].name, "id");
        assert!(!schema.objects[0].columns[0].nullable);
        assert_eq!(schema.objects[1].kind, "view");

        // Fallback tables.get path when INFORMATION_SCHEMA fails
        info_schema_fail.store(true, Ordering::SeqCst);
        let fallback = drv.get_schema("analytics", None).await.unwrap();
        assert_eq!(fallback.objects.len(), 2);
        assert_eq!(fallback.objects[0].columns[0].data_type, "INT64");
        assert_eq!(fallback.objects[1].columns[0].data_type, "DATE");

        // Free view_definition via tables.get
        let view_sql = drv
            .view_definition("analytics", None, "daily_v")
            .await
            .unwrap();
        assert_eq!(
            view_sql.as_deref(),
            Some("SELECT DATE(ts) AS day FROM events")
        );

        srv.abort();
    }

    #[tokio::test]
    async fn bigquery_layer2_classifier_blocks_dangerous_queries_and_writes_work() {
        let (base_url, recorded, srv) = spawn_mock_server(|req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "tok", "expires_in": 3600 }),
                );
            }
            if req.method == "GET" && req.target.contains("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "POST" && req.target.ends_with("/queries") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": true,
                        "numDmlAffectedRows": "2",
                        "schema": { "fields": [] },
                        "rows": []
                    }),
                );
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let token_uri = format!("{base_url}/oauth2/token");
        let (cfg, secrets) = sa_config("my-proj");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let count_after_connect = recorded.lock().unwrap().len();

        for dangerous in [
            "EXPORT DATA OPTIONS(uri='gs://bucket/*.csv', format='CSV') AS SELECT 1",
            "SELECT * FROM EXTERNAL_QUERY('proj.us.conn', 'SELECT 1')",
            "DROP TABLE analytics.events",
            "SELECT 1; DELETE FROM analytics.events WHERE true",
        ] {
            let err = drv
                .execute_read("analytics", dangerous, None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, MantaError::QueryRejected(_)),
                "expected QueryRejected for `{dangerous}`, got {err:?}"
            );
            let err2 = drv
                .explain_query("analytics", dangerous, false)
                .await
                .unwrap_err();
            assert!(matches!(err2, MantaError::QueryRejected(_)));
        }
        assert_eq!(
            recorded.lock().unwrap().len(),
            count_after_connect,
            "rejected queries must never hit GCP HTTP endpoints"
        );

        // apply_edits & apply_mutations -> Unsupported
        assert!(matches!(
            drv.apply_edits("analytics", "events", &[]).await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            drv.apply_mutations("analytics", "events", &[]).await,
            Err(MantaError::Unsupported(_))
        ));

        // execute_script rejects wrap_tx: true
        assert!(matches!(
            drv.execute_script("analytics", &["SELECT 1".into()], true, None)
                .await,
            Err(MantaError::Unsupported(_))
        ));

        // import_rows rejects single_transaction / Rollback, succeeds with StopKeep
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (ptx, _prx) = tokio::sync::mpsc::channel(4);
        assert!(matches!(
            drv.import_rows(
                "analytics",
                RowImportPlan {
                    target_table: "events".into(),
                    columns: vec!["id".into()],
                    create_table_sql: None,
                    single_transaction: true,
                    on_error: RowErrorPolicy::StopKeep,
                },
                rx,
                ptx,
            )
            .await,
            Err(MantaError::Unsupported(_))
        ));
        drop(tx);

        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (ptx, _prx) = tokio::sync::mpsc::channel(4);
        tx.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Int(1), Value::Text("a'b".into())],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(2), Value::Null],
            },
        ]))
        .await
        .unwrap();
        tx.send(ImportBatchMsg::Finish).await.unwrap();
        let outcome = drv
            .import_rows(
                "analytics",
                RowImportPlan {
                    target_table: "events".into(),
                    columns: vec!["id".into(), "name".into()],
                    create_table_sql: None,
                    single_transaction: false,
                    on_error: RowErrorPolicy::StopKeep,
                },
                rx,
                ptx,
            )
            .await
            .unwrap();
        assert_eq!(outcome.inserted, 2);
        assert_eq!(outcome.failed_count, 0);

        // import_sql rejects single_transaction: true
        let (_stx, srx) = tokio::sync::mpsc::channel(2);
        let (sptx, _sprx) = tokio::sync::mpsc::channel(2);
        assert!(matches!(
            drv.import_sql("analytics", true, false, srx, sptx).await,
            Err(MantaError::Unsupported(_))
        ));

        // execute_write surfaces numDmlAffectedRows
        let wr = drv
            .execute_write("analytics", "DELETE FROM events WHERE id < 5")
            .await
            .unwrap();
        assert_eq!(wr.rows_affected, 2);

        // Capabilities & Debug secret redaction
        let caps = drv.capabilities();
        assert!(!caps.supports_schemas);
        assert!(!caps.supports_transactions);
        assert!(caps.supports_explain);
        assert!(caps.supports_cancel);
        assert!(!caps.supports_inline_edit);
        assert!(caps.supports_pagination);

        let dbg = format!("{drv:?}");
        assert!(!dbg.contains("BEGIN PRIVATE KEY"));
        assert!(!dbg.contains("MIIEvQIB"));

        srv.abort();
    }

    #[test]
    fn bigquery_validation_path_encoding_timestamp_and_registry() {
        // Project ID validation
        assert!(validate_project_id("my-gcp-project-123").is_ok());
        assert!(validate_project_id("example.com:my-proj").is_ok());
        assert!(validate_project_id("").is_err());
        assert!(validate_project_id("..").is_err());
        assert!(validate_project_id("proj/../other").is_err());
        assert!(validate_project_id("proj?foo=bar").is_err());
        assert!(validate_project_id("proj#frag").is_err());
        assert!(validate_project_id("proj with space").is_err());

        // Path segment encoding (including "." and "..")
        assert_eq!(encode_path_segment(".").unwrap(), "%2E");
        assert_eq!(encode_path_segment("..").unwrap(), "%2E%2E");
        assert_eq!(encode_path_segment("a/b?c#d").unwrap(), "a%2Fb%3Fc%23d");
        assert!(encode_path_segment("").is_err());
        assert!(encode_path_segment("bad\0seg").is_err());

        // Timestamp formatting (scientific, microsecond, negative, passthrough)
        assert_eq!(format_bq_timestamp("1.7040672E9"), "2024-01-01T00:00:00Z");
        assert_eq!(
            format_bq_timestamp("1704067200.123456"),
            "2024-01-01T00:00:00.123456Z"
        );
        assert_eq!(format_bq_timestamp("0"), "1970-01-01T00:00:00Z");
        assert_eq!(format_bq_timestamp("-1.5"), "1969-12-31T23:59:58.5Z");
        assert_eq!(
            format_bq_timestamp("2024-01-01T00:00:00Z"),
            "2024-01-01T00:00:00Z"
        );

        // DriverRegistry registration
        let mut reg = DriverRegistry::new();
        register_builtin_drivers(&mut reg, test_ssh());
        assert!(reg.supports(EngineKind::BigQuery));
    }

    #[tokio::test]
    async fn bigquery_view_unfiltered_fetch_page_falls_back_to_query_without_count() {
        let (base_url, recorded, srv) = spawn_mock_server(|req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "tok", "expires_in": 3600 }),
                );
            }
            if req.method == "GET" && req.target.ends_with("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "GET"
                && req.target == "/bigquery/v2/projects/my-proj/datasets/analytics/tables/summary_v"
            {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "type": "VIEW",
                        "schema": { "fields": [{ "name": "k", "type": "STRING" }] }
                    }),
                );
            }
            if req.method == "POST" && req.target == "/bigquery/v2/projects/my-proj/queries" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": true,
                        "schema": { "fields": [{ "name": "k", "type": "STRING" }] },
                        "rows": [{ "f": [{ "v": "a" }] }, { "f": [{ "v": "b" }] }, { "f": [{ "v": "c" }] }]
                    }),
                );
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let token_uri = format!("{base_url}/oauth2/token");
        let (cfg, secrets) = sa_config("my-proj");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let page = drv
            .fetch_page(
                "analytics",
                PageRequest {
                    object: "summary_v".into(),
                    limit: 2,
                    offset: 0,
                    sort: Vec::new(),
                    filter: None,
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total_count, None);
        assert!(page.truncated);
        assert_eq!(page.rows.len(), 2);
        assert!(!recorded
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.target.contains("/tables/summary_v/data")));

        srv.abort();
    }

    #[tokio::test]
    async fn bigquery_stream_read_paginates_and_cancels_on_early_drop() {
        let (base_url, recorded, srv) = spawn_mock_server(|req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "tok", "expires_in": 3600 }),
                );
            }
            if req.method == "GET" && req.target.ends_with("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "POST" && req.target == "/bigquery/v2/projects/my-proj/queries" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": true,
                        "jobReference": { "projectId": "my-proj", "jobId": "job-stream-1", "location": "US" },
                        "pageToken": "p2",
                        "schema": { "fields": [{ "name": "id", "type": "INT64" }] },
                        "rows": [{ "f": [{ "v": "1" }] }, { "f": [{ "v": "2" }] }]
                    }),
                );
            }
            if req.method == "GET" && req.target.contains("/queries/job-stream-1") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "jobComplete": true,
                        "rows": [{ "f": [{ "v": "3" }] }]
                    }),
                );
            }
            if req.method == "POST" && req.target.contains("/jobs/job-stream-1/cancel") {
                return MockHttpReply::json("200 OK", serde_json::json!({}));
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let token_uri = format!("{base_url}/oauth2/token");
        let (cfg, secrets) = sa_config("my-proj");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Full multi-page stream
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let sent = drv
            .stream_read(
                "analytics",
                ReadSource::Object {
                    object: "events".into(),
                    filter: Some("id > 0".into()),
                    sort: vec![SortSpec {
                        column: "id".into(),
                        direction: SortDirection::Asc,
                    }],
                },
                2,
                tx,
            )
            .await
            .unwrap();
        assert_eq!(sent, 3);
        let mut collected = Vec::new();
        while let Some(msg) = rx.recv().await {
            if let ReadBatch::Rows(r) = msg {
                collected.extend(r);
            }
        }
        assert_eq!(collected.len(), 3);
        assert_eq!(collected[2], vec![Value::Int(3)]);

        // Unsafe ReadSource::Object filter rejected locally before HTTP
        let before = recorded.lock().unwrap().len();
        let (tx2, _rx2) = tokio::sync::mpsc::channel(4);
        let err = drv
            .stream_read(
                "analytics",
                ReadSource::Object {
                    object: "events".into(),
                    filter: Some("1=1); DROP TABLE events --".into()),
                    sort: Vec::new(),
                },
                10,
                tx2,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::QueryRejected(_)));
        assert_eq!(recorded.lock().unwrap().len(), before);

        // Early receiver drop mid-stream triggers server-side POST /jobs/{jobId}/cancel.
        let (tx_drop, mut rx_drop) = tokio::sync::mpsc::channel(1);
        let stream_task = tokio::spawn(async move {
            drv.stream_read(
                "analytics",
                ReadSource::Query("SELECT id FROM events".into()),
                1,
                tx_drop,
            )
            .await
        });
        assert!(matches!(rx_drop.recv().await, Some(ReadBatch::Columns(_))));
        assert!(matches!(rx_drop.recv().await, Some(ReadBatch::Rows(_))));
        drop(rx_drop);

        let sent_before_drop = stream_task.await.unwrap().unwrap();
        assert_eq!(sent_before_drop, 1);
        assert!(
            recorded.lock().unwrap().iter().any(|r| {
                r.method == "POST"
                    && r.target == "/bigquery/v2/projects/my-proj/jobs/job-stream-1/cancel?location=US"
            }),
            "dropping stream receiver mid-pagination must dispatch jobs.cancel"
        );

        srv.abort();
    }

    #[tokio::test]
    async fn bigquery_tabledata_list_follows_page_token_on_short_responses_without_queries() {
        let (base_url, recorded, srv) = spawn_mock_server(|req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "tok", "expires_in": 3600 }),
                );
            }
            if req.method == "GET" && req.target.ends_with("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "GET"
                && req.target == "/bigquery/v2/projects/my-proj/datasets/analytics/tables/wide_tbl"
            {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "type": "TABLE",
                        "numRows": "100",
                        "schema": {
                            "fields": [{ "name": "id", "type": "INT64", "mode": "REQUIRED" }]
                        }
                    }),
                );
            }
            if req.method == "GET"
                && req
                    .target
                    .starts_with("/bigquery/v2/projects/my-proj/datasets/analytics/tables/wide_tbl/data")
            {
                if req.target.contains("pageToken=td-p2") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "totalRows": "100",
                            "pageToken": "td-p3",
                            "rows": [
                                { "f": [{ "v": "3" }] },
                                { "f": [{ "v": "4" }] }
                            ]
                        }),
                    );
                }
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "totalRows": "100",
                        "pageToken": "td-p2",
                        "rows": [
                            { "f": [{ "v": "1" }] },
                            { "f": [{ "v": "2" }] }
                        ]
                    }),
                );
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let token_uri = format!("{base_url}/oauth2/token");
        let (cfg, secrets) = sa_config("my-proj");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let page = drv
            .fetch_page(
                "analytics",
                PageRequest {
                    object: "wide_tbl".into(),
                    limit: 4,
                    offset: 0,
                    sort: Vec::new(),
                    filter: None,
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total_count, Some(100));
        assert!(page.truncated);
        assert_eq!(
            page.rows,
            vec![
                vec![Value::Int(1)],
                vec![Value::Int(2)],
                vec![Value::Int(3)],
                vec![Value::Int(4)],
            ]
        );

        let reqs = recorded.lock().unwrap();
        assert!(
            !reqs
                .iter()
                .any(|r| r.method == "POST" && r.target.ends_with("/queries")),
            "paginated tabledata.list must NEVER call POST /queries"
        );
        let data_reqs: Vec<&RecordedRequest> = reqs
            .iter()
            .filter(|r| r.target.contains("/tables/wide_tbl/data"))
            .collect();
        assert_eq!(data_reqs.len(), 2);
        assert!(data_reqs[0].target.contains("startIndex=0"));
        assert!(data_reqs[0].target.contains("maxResults=4"));
        assert!(data_reqs[1].target.contains("pageToken=td-p2"));
        assert!(data_reqs[1].target.contains("maxResults=2"));

        srv.abort();
    }

    #[test]
    fn bigquery_credential_token_uri_rejects_ssrf_and_allows_trusted_google_hosts() {
        for allowed in [
            "https://oauth2.googleapis.com/token",
            "https://accounts.google.com/o/oauth2/token",
            "https://sts.googleapis.com/v1/token",
            "https://iamcredentials.googleapis.com/v1/token",
        ] {
            let sa = serde_json::json!({
                "type": "service_account",
                "client_email": "bot@proj.iam.gserviceaccount.com",
                "private_key": TEST_RSA_PKCS8_PEM,
                "token_uri": allowed,
            })
            .to_string();
            assert!(
                parse_service_account_json(&sa, None).is_ok(),
                "expected allowed token_uri `{allowed}`"
            );

            let adc = serde_json::json!({
                "type": "authorized_user",
                "client_id": "cid",
                "client_secret": "csec",
                "refresh_token": "rtok",
                "token_uri": allowed,
            })
            .to_string();
            assert!(
                parse_adc_json(&adc, None).is_ok(),
                "expected allowed ADC token_uri `{allowed}`"
            );
        }

        for rejected in [
            "https://evil.example.com/token",
            "https://169.254.169.254/token",
            "http://127.0.0.1:9999/token",
            "https://127.0.0.1:9999/token",
            "https://localhost/token",
            "http://oauth2.googleapis.com/token",
            "https://user:pass@oauth2.googleapis.com/token",
            "https://evil-googleapis.com/token",
            "https://oauth2.googleapis.com.evil.com/token",
        ] {
            let sa = serde_json::json!({
                "type": "service_account",
                "client_email": "bot@proj.iam.gserviceaccount.com",
                "private_key": TEST_RSA_PKCS8_PEM,
                "token_uri": rejected,
            })
            .to_string();
            assert!(
                matches!(parse_service_account_json(&sa, None), Err(MantaError::Auth(_))),
                "expected SSRF rejection in SA JSON for `{rejected}`"
            );

            let adc = serde_json::json!({
                "type": "authorized_user",
                "client_id": "cid",
                "client_secret": "csec",
                "refresh_token": "rtok",
                "token_uri": rejected,
            })
            .to_string();
            assert!(
                matches!(parse_adc_json(&adc, None), Err(MantaError::Auth(_))),
                "expected SSRF rejection in ADC JSON for `{rejected}`"
            );
        }
    }

    #[tokio::test]
    async fn bigquery_error_mapping_and_bounded_credential_file_cap() {
        let (base_url, _recorded, srv) = spawn_mock_server(|req| {
            if req.method == "POST" && req.target == "/oauth2/token" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({ "access_token": "tok", "expires_in": 3600 }),
                );
            }
            if req.method == "GET" && req.target.ends_with("/datasets?maxResults=1") {
                return MockHttpReply::json("200 OK", serde_json::json!({ "datasets": [] }));
            }
            if req.method == "POST" && req.target.ends_with("/queries") {
                if req.body.contains("FORBIDDEN_TEST") {
                    return MockHttpReply::json(
                        "403 Forbidden",
                        serde_json::json!({
                            "error": {
                                "code": 403,
                                "message": "Access Denied: Dataset analytics",
                                "errors": [{ "reason": "accessDenied", "message": "Access Denied" }]
                            }
                        }),
                    );
                }
                return MockHttpReply::json(
                    "400 Bad Request",
                    serde_json::json!({
                        "error": {
                            "code": 400,
                            "message": "Unrecognized name: bad_col",
                            "errors": [{ "reason": "invalidQuery", "message": "Unrecognized name: bad_col" }]
                        }
                    }),
                );
            }
            MockHttpReply::json("404 Not Found", serde_json::json!({}))
        })
        .await;

        let token_uri = format!("{base_url}/oauth2/token");
        let (cfg, secrets) = sa_config("my-proj");
        let drv = BigQueryDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&base_url),
                token_uri: Some(&token_uri),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let err_400 = drv
            .execute_read("analytics", "SELECT bad_col FROM events", None)
            .await
            .unwrap_err();
        assert!(matches!(err_400, MantaError::Driver(ref m) if m.contains("invalidQuery") && m.contains("bad_col")));

        let err_403 = drv
            .execute_read("analytics", "SELECT 'FORBIDDEN_TEST'", None)
            .await
            .unwrap_err();
        assert!(matches!(err_403, MantaError::Auth(ref m) if m.contains("accessDenied")));

        // Oversized credential file (> 1 MiB) is rejected by bounded read.
        let dir = tempfile::tempdir().unwrap();
        let huge = dir.path().join("huge.json");
        std::fs::write(&huge, vec![b' '; MAX_CREDENTIAL_FILE_BYTES + 16]).unwrap();
        let err_big = read_file_bounded(&huge, MAX_CREDENTIAL_FILE_BYTES)
            .await
            .unwrap_err();
        assert!(matches!(err_big, MantaError::Auth(ref m) if m.contains("exceeds")));

        // Default endpoint forces TLS when cfg.host is None, even if cfg.tls.enabled is false.
        let mut default_cfg = ConnectionConfig::new("bq-def", EngineKind::BigQuery, EnvTag::Local);
        default_cfg.tls.enabled = false;
        let ep = resolve_endpoint(&default_cfg, None).unwrap();
        assert_eq!(ep.remote_host, "bigquery.googleapis.com");
        assert_eq!(ep.remote_port, 443);
        assert!(ep.tls_enabled);

        srv.abort();
    }

    #[test]
    fn bigquery_split_dot_parts_handles_single_backticks_and_rejects_empty_segments() {
        assert_eq!(
            split_dot_parts_respecting_backticks("`my-proj.my_ds.my_tbl`").unwrap(),
            vec!["my-proj", "my_ds", "my_tbl"]
        );
        assert_eq!(
            split_dot_parts_respecting_backticks("`my-proj`.`my_ds`.`my_tbl`").unwrap(),
            vec!["my-proj", "my_ds", "my_tbl"]
        );
        assert_eq!(
            split_dot_parts_respecting_backticks("`my_ds.my_tbl`").unwrap(),
            vec!["my_ds", "my_tbl"]
        );
        assert_eq!(
            split_bq_object("def-proj", Some("def_ds"), "`other-proj.ds.tbl`").unwrap(),
            ("other-proj".into(), "ds".into(), "tbl".into())
        );
        for bad in ["a..b", ".a", "a.", "`a..b`", "`unclosed", "``"] {
            assert!(
                split_dot_parts_respecting_backticks(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }
}
