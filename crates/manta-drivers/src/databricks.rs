//! Databricks SQL Statement Execution API driver (`/api/2.0/sql/statements`).
//!
//! - Authentication: Personal Access Token (`Pat`), OAuth 2.0 Service Principal M2M
//!   (`client_credentials` at `/oidc/v1/token` with single-flight caching and 401 retry),
//!   and Interactive OAuth 2.0 U2M PKCE (`OAuthSession` + OIDC discovery + keyring persistence).
//! - Protocol: `POST /api/2.0/sql/statements`, `GET /api/2.0/sql/statements/{id}` polling via
//!   `AsyncJobPoller`, `INLINE` multi-chunk (`/result/chunks/{idx}`) and `EXTERNAL_LINKS`
//!   presigned cloud storage chunk downloads (separate no-redirect client, zero Databricks Bearer
//!   leakage, SSRF allowlist, header stripping, 128 MiB post-decompression cap, sanitized errors),
//!   and `POST /api/2.0/sql/statements/{id}/cancel` on drop / `close()`.
//! - Introspection: Unity Catalog (`SHOW CATALOGS`, `` `<catalog>`.`information_schema` ``)
//!   with automatic `hive_metastore` fallback (`SHOW SCHEMAS`, `SHOW TABLES`, `DESCRIBE`).

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{
    ConnectionConfig, DatabricksAuthMode, EngineKind, EngineOptions, ResolvedSecrets,
};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, FailedRow, FailedStatement,
    ImportBatchMsg, ObjectSchema, PageRequest, QueryResult, ReadBatch, ReadSource, RowErrorPolicy,
    RowImportOutcome, RowImportPlan, RowImportProgress, RowMutation, SchemaSummary,
    ScriptRunResult, ScriptStatementOutcome, SortDirection, SortSpec, SqlChunk, SqlImportOutcome,
    SqlImportProgress, SqlStreamMsg, TokenPersistFn, Value, script_sql_preview,
};
use manta_core::{MantaError, Result};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{Client, Method, StatusCode, Url};
use serde::Deserialize;

use crate::http::{
    AsyncCancelGuard, AsyncJobPoller, DEFAULT_CONNECT_TIMEOUT, HttpResponse,
    MAX_HTTP_RESPONSE_BYTES, MantaHttpClient, PollOutcome, sanitize_reqwest_error,
};
use crate::oauth::{
    DEFAULT_TOKEN_EXPIRES_IN_SECS, OAuthProviderConfig, OAuthSession, REFRESH_LEEWAY_SECS,
    validate_endpoint_url,
};
use crate::sql_util::quote_ident;
use crate::ssh::SshTunnelManager;

const DEFAULT_DATABRICKS_PORT: u16 = 443;
const DEFAULT_WAIT_TIMEOUT: &str = "10s";
const MAX_RESULT_CHUNKS: usize = 10_000;
const IMPORT_BATCH_ROWS: usize = 500;
const IMPORT_BATCH_MAX_SQL_BYTES: usize = 512 * 1024;
const MAX_ERROR_SNIPPET_CHARS: usize = 400;
const CLIENT_USER_AGENT: &str = concat!("manta/", env!("CARGO_PKG_VERSION"));

/// Databricks SQL Statement Execution API driver adapter.
pub struct DatabricksDriver {
    client: DatabricksClient,
    warehouse_id: String,
    default_catalog: Option<String>,
    default_schema: Option<String>,
    poller: AsyncJobPoller,
    closed: AtomicBool,
}

#[derive(Clone)]
struct DatabricksClient {
    http: Arc<MantaHttpClient>,
    chunk_client: Client,
    auth: Arc<DatabricksAuth>,
    max_chunk_bytes: usize,
    active_queries: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    cancels_fired: Arc<AtomicU64>,
}

impl fmt::Debug for DatabricksDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabricksDriver")
            .field("base_url", &self.client.http.base_url())
            .field("warehouse_id", &self.warehouse_id)
            .field("auth", &self.client.auth)
            .field("default_catalog", &self.default_catalog)
            .field("default_schema", &self.default_schema)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish()
    }
}

impl fmt::Debug for DatabricksClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabricksClient")
            .field("base_url", &self.http.base_url())
            .field("auth", &self.auth)
            .field("max_chunk_bytes", &self.max_chunk_bytes)
            .finish()
    }
}

struct ExtractedDatabricksOptions {
    workspace_host: String,
    http_path: String,
    catalog: Option<String>,
    schema: Option<String>,
    auth_mode: DatabricksAuthMode,
    oauth_client_id: Option<String>,
    oauth_redirect_port: Option<u16>,
}

struct ResolvedEndpoint {
    remote_host: String,
    remote_port: u16,
    tls_enabled: bool,
}

#[derive(Default)]
struct ConnectOverrides<'a> {
    base_url: Option<&'a str>,
    token_url: Option<&'a str>,
}

impl DatabricksDriver {
    /// Connects to Databricks SQL Warehouse using `EngineOptions::Databricks` and verifies
    /// credentials with a `SELECT 1` liveness probe.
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
        let opts = extract_databricks_options(cfg)?;
        let warehouse_id = extract_warehouse_id(&opts.http_path)?;
        let endpoint = resolve_endpoint(cfg, &opts.workspace_host, overrides.base_url)?;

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

        // Separate client for EXTERNAL_LINKS presigned cloud storage chunks:
        // - no redirects (Policy::none())
        // - never sends client certs or Databricks Authorization headers
        let chunk_client = build_chunk_client(&cfg_eff.tls)?;

        let auth = Arc::new(
            DatabricksAuth::resolve(&http, &opts, secrets, token_persist, overrides.token_url)
                .await?,
        );

        let default_catalog = clean_opt(opts.catalog.as_deref())
            .or_else(|| clean_opt(cfg.default_database.as_deref()))
            .map(str::to_string);
        let default_schema = clean_opt(opts.schema.as_deref())
            .or_else(|| cfg.engine.spec().default_schema)
            .map(str::to_string);

        let driver = Self {
            client: DatabricksClient {
                http,
                chunk_client,
                auth,
                max_chunk_bytes: MAX_HTTP_RESPONSE_BYTES,
                active_queries: Arc::new(Mutex::new(HashMap::new())),
                cancels_fired: Arc::new(AtomicU64::new(0)),
            },
            warehouse_id,
            default_catalog,
            default_schema,
            poller: AsyncJobPoller::new(),
            closed: AtomicBool::new(false),
        };

        driver.ping().await?;

        Ok(driver)
    }

    /// Number of server-side statement cancellations fired (test/diagnostic hook).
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
        clean_opt(Some(database)).or(self.default_catalog.as_deref())
    }

    fn validate_read_query(sql: &str) -> Result<()> {
        let classification = QueryClassifier::classify(EngineKind::Databricks, sql);
        if classification.kind != StatementKind::Read || classification.statement_count != 1 {
            return Err(MantaError::QueryRejected(format!(
                "Databricks read-only execution rejected a non-read or multi-statement query: {}",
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

    async fn ping(&self) -> Result<()> {
        self.execute_read_internal(
            self.default_catalog.as_deref(),
            self.default_schema.as_deref(),
            "SELECT 1",
            Some(1),
        )
        .await?;
        Ok(())
    }

    async fn execute_read_internal(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        self.ensure_open()?;
        Self::validate_read_query(sql)?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.execute_statement_with_fallback(catalog, schema, clean, limit, true)
            .await
    }

    async fn execute_write_internal(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
    ) -> Result<QueryResult> {
        self.ensure_open()?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.execute_statement(catalog, schema, clean, None, "INLINE")
            .await
    }

    async fn execute_statement_with_fallback(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        limit: Option<usize>,
        allow_external_retry: bool,
    ) -> Result<QueryResult> {
        match self
            .execute_statement(catalog, schema, sql, limit, "INLINE")
            .await
        {
            Ok(res) => Ok(res),
            Err(err) if allow_external_retry && is_inline_size_limit_error(&err) => {
                self.execute_statement(catalog, schema, sql, limit, "EXTERNAL_LINKS")
                    .await
            }
            Err(err) => Err(err),
        }
    }

    async fn submit_and_poll_statement(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        disposition: &str,
    ) -> Result<(
        StatementResponse,
        Option<String>,
        Option<Arc<AtomicBool>>,
        AsyncCancelGuard,
    )> {
        let initial = self
            .client
            .post_statement(&self.warehouse_id, catalog, schema, sql, disposition)
            .await?;

        let stmt_id = initial
            .statement_id
            .as_deref()
            .and_then(|s| clean_opt(Some(s)))
            .map(str::to_string);

        if let Some(id) = stmt_id.as_deref() {
            validate_statement_id(id)?;
        }

        let state_str = initial
            .status
            .as_ref()
            .map(|s| s.state.as_str())
            .unwrap_or("");

        if is_state_in_progress(state_str) {
            let id = stmt_id.clone().ok_or_else(|| {
                MantaError::Driver(
                    "Databricks pending/running statement response missing statement_id".into(),
                )
            })?;
            let (done_flag, guard) = self.client.arm_cancel(&id)?;

            let client = self.client.clone();
            let id_poll = id.clone();
            let done_poll = done_flag.clone();
            let completed = self
                .poller
                .poll(guard, move || {
                    let client = client.clone();
                    let id = id_poll.clone();
                    let done_flag = done_poll.clone();
                    async move {
                        let resp = match client.get_statement(&id).await {
                            Ok(r) => r,
                            Err(e) => {
                                client.untrack(&id, &done_flag);
                                return Err(e);
                            }
                        };
                        let st = resp
                            .status
                            .as_ref()
                            .map(|s| s.state.as_str())
                            .unwrap_or("");
                        if is_state_in_progress(st) {
                            Ok(PollOutcome::Pending)
                        } else {
                            if let Err(e) = check_terminal_statement_status(&resp) {
                                client.untrack(&id, &done_flag);
                                return Err(e);
                            }
                            Ok(PollOutcome::Complete(resp))
                        }
                    }
                })
                .await?;

            // Re-arm cancel guard for subsequent chunk fetches/downloads.
            let guard2 = if has_pending_chunks_or_external_links(&completed) {
                self.client.make_cancel_guard(&id, done_flag.clone())
            } else {
                self.client.untrack(&id, &done_flag);
                AsyncCancelGuard::disarmed()
            };
            return Ok((completed, Some(id), Some(done_flag), guard2));
        }

        check_terminal_statement_status(&initial)?;

        let (done_flag, guard) = if has_pending_chunks_or_external_links(&initial)
            && let Some(id) = stmt_id.as_deref()
        {
            let (df, g) = self.client.arm_cancel(id)?;
            (Some(df), g)
        } else {
            (None, AsyncCancelGuard::disarmed())
        };

        Ok((initial, stmt_id, done_flag, guard))
    }

    async fn execute_statement(
        &self,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        limit: Option<usize>,
        disposition: &str,
    ) -> Result<QueryResult> {
        let start = Instant::now();
        let (completed, stmt_id, done_flag, mut guard) = self
            .submit_and_poll_statement(catalog, schema, sql, disposition)
            .await?;

        let manifest = completed.manifest.as_ref();
        let col_specs = manifest_columns(manifest);
        let total_chunks = manifest.and_then(|m| m.total_chunk_count).unwrap_or(1);
        let mut truncated = manifest.and_then(|m| m.truncated).unwrap_or(false);
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut highest_chunk_seen: Option<usize> = None;

        let mut current_result = completed.result.map(|r| (0usize, r));
        let mut chunks_fetched = 0usize;

        while let Some((logical_chunk_idx, res_data)) = current_result.take() {
            let effective_idx = res_data
                .chunk_index
                .unwrap_or(logical_chunk_idx)
                .max(logical_chunk_idx);
            highest_chunk_seen =
                Some(highest_chunk_seen.map_or(effective_idx, |prev| prev.max(effective_idx)));

            let mut link_next_idx = res_data.next_chunk_index;
            let mut link_next_internal = res_data.next_chunk_internal_link.clone();

            if let Some(links) = res_data.external_links.as_ref()
                && !links.is_empty()
            {
                for link in links {
                    if let Some(lim) = limit
                        && rows.len() >= lim
                    {
                        truncated = true;
                        break;
                    }
                    if let Some(ci) = link.chunk_index {
                        highest_chunk_seen =
                            Some(highest_chunk_seen.map_or(ci, |prev| prev.max(ci)));
                    }
                    if link.next_chunk_index.is_some() {
                        link_next_idx = link.next_chunk_index;
                    }
                    if link.next_chunk_internal_link.is_some() {
                        link_next_internal = link.next_chunk_internal_link.clone();
                    }

                    let ext_url = match link.external_link.as_deref().and_then(|s| clean_opt(Some(s))) {
                        Some(u) => u,
                        None => continue,
                    };
                    let raw_rows = match self
                        .client
                        .download_external_chunk(ext_url, link.http_headers.as_ref())
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => {
                            if let (Some(id), Some(df)) = (stmt_id.as_deref(), done_flag.as_deref()) {
                                self.client.untrack(id, df);
                            }
                            guard.finish();
                            return Err(e);
                        }
                    };
                    append_rows(&col_specs, raw_rows, limit, &mut rows, &mut truncated);
                }
            } else if let Some(data_array) = res_data.data_array {
                append_rows(&col_specs, data_array, limit, &mut rows, &mut truncated);
            }

            let next_idx = resolve_next_chunk_index(
                link_next_idx,
                link_next_internal.as_deref(),
                highest_chunk_seen,
                total_chunks,
            )?;

            if let Some(lim) = limit
                && rows.len() >= lim
            {
                if next_idx.is_some() {
                    truncated = true;
                }
                break;
            }

            let Some(next_chunk) = next_idx else {
                break;
            };

            chunks_fetched += 1;
            if chunks_fetched > MAX_RESULT_CHUNKS {
                truncated = true;
                break;
            }

            let id = match stmt_id.as_deref() {
                Some(id) => id,
                None => break,
            };

            match self.client.get_result_chunk(id, next_chunk).await {
                Ok(next_data) => current_result = Some((next_chunk, next_data)),
                Err(e) => {
                    if let Some(df) = done_flag.as_deref() {
                        self.client.untrack(id, df);
                    }
                    guard.finish();
                    return Err(e);
                }
            }
        }

        if let (Some(id), Some(df)) = (stmt_id.as_deref(), done_flag.as_deref()) {
            self.client.untrack(id, df);
        }
        guard.finish();

        let columns: Vec<ColumnInfo> = col_specs.into_iter().map(|c| c.info).collect();
        let rows_affected = infer_rows_affected(&columns, &rows);

        Ok(QueryResult {
            columns,
            rows,
            rows_affected,
            execution_time_ms: start.elapsed().as_millis() as u64,
            truncated,
            total_count: None,
            row_ids: Vec::new(),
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
        let batch_size = batch.max(1);
        let (completed, stmt_id, done_flag, mut guard) = match self
            .submit_and_poll_statement(catalog, schema, sql, "INLINE")
            .await
        {
            Ok(v) => v,
            Err(err) if is_inline_size_limit_error(&err) => {
                self.submit_and_poll_statement(catalog, schema, sql, "EXTERNAL_LINKS")
                    .await?
            }
            Err(err) => return Err(err),
        };

        let manifest = completed.manifest.as_ref();
        let col_specs = manifest_columns(manifest);
        let total_chunks = manifest.and_then(|m| m.total_chunk_count).unwrap_or(1);
        let col_infos: Vec<ColumnInfo> = col_specs.iter().map(|c| c.info.clone()).collect();

        if tx.send(ReadBatch::Columns(col_infos)).await.is_err() {
            self.cancel_stream_if_active(stmt_id.as_deref(), done_flag.as_deref())
                .await;
            guard.finish();
            return Ok(0);
        }

        let mut sent = 0u64;
        let mut pending: Vec<Vec<Value>> = Vec::with_capacity(batch_size.min(1024));
        let mut highest_chunk_seen: Option<usize> = None;
        let mut current_result = completed.result.map(|r| (0usize, r));
        let mut chunks_fetched = 0usize;

        while let Some((logical_chunk_idx, res_data)) = current_result.take() {
            let effective_idx = res_data
                .chunk_index
                .unwrap_or(logical_chunk_idx)
                .max(logical_chunk_idx);
            highest_chunk_seen =
                Some(highest_chunk_seen.map_or(effective_idx, |prev| prev.max(effective_idx)));

            let mut link_next_idx = res_data.next_chunk_index;
            let mut link_next_internal = res_data.next_chunk_internal_link.clone();

            if let Some(links) = res_data.external_links.as_ref()
                && !links.is_empty()
            {
                for link in links {
                    if let Some(ci) = link.chunk_index {
                        highest_chunk_seen =
                            Some(highest_chunk_seen.map_or(ci, |prev| prev.max(ci)));
                    }
                    if link.next_chunk_index.is_some() {
                        link_next_idx = link.next_chunk_index;
                    }
                    if link.next_chunk_internal_link.is_some() {
                        link_next_internal = link.next_chunk_internal_link.clone();
                    }

                    let Some(ext_url) = link
                        .external_link
                        .as_deref()
                        .and_then(|s| clean_opt(Some(s)))
                    else {
                        continue;
                    };

                    let raw_rows = match self
                        .client
                        .download_external_chunk(ext_url, link.http_headers.as_ref())
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => {
                            if let (Some(id), Some(df)) = (stmt_id.as_deref(), done_flag.as_deref())
                            {
                                self.client.untrack(id, df);
                            }
                            guard.finish();
                            return Err(e);
                        }
                    };

                    if !emit_stream_rows(
                        &tx,
                        &col_specs,
                        raw_rows,
                        batch_size,
                        &mut pending,
                        &mut sent,
                    )
                    .await
                    {
                        self.cancel_stream_if_active(stmt_id.as_deref(), done_flag.as_deref())
                            .await;
                        guard.finish();
                        return Ok(sent);
                    }
                }
            } else if let Some(data_array) = res_data.data_array
                && !emit_stream_rows(
                    &tx,
                    &col_specs,
                    data_array,
                    batch_size,
                    &mut pending,
                    &mut sent,
                )
                .await
            {
                self.cancel_stream_if_active(stmt_id.as_deref(), done_flag.as_deref())
                    .await;
                guard.finish();
                return Ok(sent);
            }

            let next_idx = resolve_next_chunk_index(
                link_next_idx,
                link_next_internal.as_deref(),
                highest_chunk_seen,
                total_chunks,
            )?;

            let Some(next_chunk) = next_idx else {
                break;
            };

            chunks_fetched += 1;
            if chunks_fetched > MAX_RESULT_CHUNKS {
                break;
            }

            let Some(id) = stmt_id.as_deref() else {
                break;
            };

            match self.client.get_result_chunk(id, next_chunk).await {
                Ok(next_data) => current_result = Some((next_chunk, next_data)),
                Err(e) => {
                    if let Some(df) = done_flag.as_deref() {
                        self.client.untrack(id, df);
                    }
                    guard.finish();
                    return Err(e);
                }
            }
        }

        if !pending.is_empty() {
            let n = pending.len() as u64;
            if tx.send(ReadBatch::Rows(pending)).await.is_ok() {
                sent += n;
            }
        }
        if let (Some(id), Some(df)) = (stmt_id.as_deref(), done_flag.as_deref()) {
            self.client.untrack(id, df);
        }
        guard.finish();
        Ok(sent)
    }

    async fn cancel_stream_if_active(
        &self,
        stmt_id: Option<&str>,
        done_flag: Option<&AtomicBool>,
    ) {
        if let (Some(id), Some(df)) = (stmt_id, done_flag)
            && self.client.claim_cancel(id, df)
        {
            send_databricks_cancel(
                &self.client.http,
                &self.client.auth,
                id,
                &self.client.cancels_fired,
            )
            .await;
        }
    }

    async fn get_schema_unity_catalog(
        &self,
        catalog: &str,
        schema_opt: Option<&str>,
        table_opt: Option<&str>,
    ) -> Result<SchemaSummary> {
        let quoted_cat = quote_ident(EngineKind::Databricks, &catalog.replace('\0', ""));
        let obj_predicate = match (schema_opt, table_opt) {
            (Some(sch), Some(tbl)) => format!(
                " AND lower(table_schema) = lower({}) AND lower(table_name) = lower({})",
                quote_sql_string(sch),
                quote_sql_string(tbl)
            ),
            (None, Some(tbl)) => {
                format!(" AND lower(table_name) = lower({})", quote_sql_string(tbl))
            }
            _ => String::new(),
        };

        let tables_sql = format!(
            "SELECT table_schema, table_name, table_type \
             FROM {quoted_cat}.`information_schema`.`tables` \
             WHERE lower(table_schema) <> 'information_schema'{obj_predicate} \
             ORDER BY table_schema, table_name"
        );
        let columns_sql = format!(
            "SELECT table_schema, table_name, column_name, data_type, is_nullable, column_default \
             FROM {quoted_cat}.`information_schema`.`columns` \
             WHERE lower(table_schema) <> 'information_schema'{obj_predicate} \
             ORDER BY table_schema, table_name, ordinal_position"
        );

        let (tables_res, cols_res) = tokio::try_join!(
            self.execute_read_internal(Some(catalog), None, &tables_sql, None),
            self.execute_read_internal(Some(catalog), None, &columns_sql, None),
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

        Ok(SchemaSummary {
            database: catalog.to_string(),
            objects,
        })
    }

    async fn get_schema_hive_fallback(
        &self,
        catalog: &str,
        schema_opt: Option<&str>,
        table_opt: Option<&str>,
    ) -> Result<SchemaSummary> {
        let quoted_cat = quote_ident(EngineKind::Databricks, &catalog.replace('\0', ""));

        if let Some(table_name) = table_opt {
            let target_schema = schema_opt
                .or(self.default_schema.as_deref())
                .unwrap_or("default");
            let columns = self
                .describe_table_columns(catalog, target_schema, table_name)
                .await?;
            return Ok(SchemaSummary {
                database: catalog.to_string(),
                objects: vec![ObjectSchema {
                    name: table_name.to_string(),
                    schema: Some(target_schema.to_string()),
                    kind: "table".into(),
                    columns,
                    indexes: Vec::new(),
                    foreign_keys: Vec::new(),
                }],
            });
        }

        let schemas_sql = format!("SHOW SCHEMAS IN {quoted_cat}");
        let schemas_res = self
            .execute_read_internal(Some(catalog), None, &schemas_sql, None)
            .await?;
        let schema_col = schemas_res
            .columns
            .iter()
            .position(|c| {
                c.name.eq_ignore_ascii_case("databaseName")
                    || c.name.eq_ignore_ascii_case("namespace")
                    || c.name.eq_ignore_ascii_case("schema_name")
            })
            .unwrap_or(0);

        let mut schemas: Vec<String> = schemas_res
            .rows
            .into_iter()
            .filter_map(|r| r.into_iter().nth(schema_col))
            .filter_map(|v| match v {
                Value::Null => None,
                other => {
                    let s = other.to_string();
                    let trimmed = s.trim();
                    (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("information_schema"))
                        .then(|| trimmed.to_string())
                }
            })
            .collect();
        schemas.sort();
        schemas.dedup();

        let mut objects = Vec::new();
        for sch in schemas {
            let quoted_sch = quote_ident(EngineKind::Databricks, &sch.replace('\0', ""));
            let tables_sql = format!("SHOW TABLES IN {quoted_cat}.{quoted_sch}");
            let tables_res = match self
                .execute_read_internal(Some(catalog), Some(&sch), &tables_sql, None)
                .await
            {
                Ok(r) => r,
                Err(e @ (MantaError::Cancelled | MantaError::Auth(_) | MantaError::Connection(_))) => return Err(e),
                Err(_) => continue,
            };

            let name_col = tables_res
                .columns
                .iter()
                .position(|c| {
                    c.name.eq_ignore_ascii_case("tableName")
                        || c.name.eq_ignore_ascii_case("table_name")
                        || c.name.eq_ignore_ascii_case("name")
                })
                .unwrap_or_else(|| {
                    if tables_res.columns.len() >= 2
                        && (tables_res.columns[0].name.eq_ignore_ascii_case("database")
                            || tables_res.columns[0]
                                .name
                                .eq_ignore_ascii_case("namespace"))
                    {
                        1
                    } else {
                        0
                    }
                });

            let temp_col = tables_res
                .columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case("isTemporary"));

            for row in tables_res.rows {
                if let Some(ti) = temp_col
                    && matches!(row.get(ti), Some(Value::Bool(true)))
                {
                    continue;
                }
                let Some(table_name) = row.get(name_col).and_then(|v| match v {
                    Value::Null => None,
                    other => {
                        let s = other.to_string();
                        let trimmed = s.trim();
                        (!trimmed.is_empty()).then(|| trimmed.to_string())
                    }
                }) else {
                    continue;
                };

                let columns = match self
                    .describe_table_columns(catalog, &sch, &table_name)
                    .await
                {
                    Ok(cols) => cols,
                    Err(e @ (MantaError::Cancelled | MantaError::Auth(_) | MantaError::Connection(_))) => return Err(e),
                    Err(_) => Vec::new(),
                };

                objects.push(ObjectSchema {
                    name: table_name,
                    schema: Some(sch.clone()),
                    kind: "table".into(),
                    columns,
                    indexes: Vec::new(),
                    foreign_keys: Vec::new(),
                });
            }
        }

        Ok(SchemaSummary {
            database: catalog.to_string(),
            objects,
        })
    }

    async fn describe_table_columns(
        &self,
        catalog: &str,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ColumnInfo>> {
        let qualified = quote_databricks_object(Some(catalog), Some(schema), table);
        // Use `DESCRIBE <qualified>` (not `DESCRIBE TABLE`) so QueryClassifier accepts it as Read.
        let sql = format!("DESCRIBE {qualified}");
        let res = self
            .execute_read_internal(Some(catalog), Some(schema), &sql, None)
            .await?;

        let mut cols = Vec::new();
        for row in res.rows {
            let Some(col_val) = row.first() else {
                continue;
            };
            if matches!(col_val, Value::Null) {
                break;
            }
            let col_name = col_val.to_string();
            let trimmed = col_name.trim();
            // Databricks DESCRIBE emits blank / `# Partition Information` / `# Clustering Information`
            // divider rows after the column list.
            if trimmed.is_empty() || trimmed.starts_with('#') {
                break;
            }
            let data_type = row
                .get(1)
                .filter(|v| !matches!(v, Value::Null))
                .map(|v| v.to_string())
                .unwrap_or_default();
            cols.push(ColumnInfo {
                name: trimmed.to_string(),
                data_type,
                nullable: true,
                ..Default::default()
            });
        }
        Ok(cols)
    }
}

#[async_trait]
impl DriverAdapter for DatabricksDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::Databricks
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::Tabular,
            supports_schemas: true,
            supports_transactions: false,
            supports_explain: true,
            supports_cancel: true,
            supports_inline_edit: false,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        self.ensure_open()?;
        match self
            .execute_read_internal(None, None, "SHOW CATALOGS", None)
            .await
        {
            Ok(res) => {
                let col_idx = res
                    .columns
                    .iter()
                    .position(|c| c.name.eq_ignore_ascii_case("catalog"))
                    .unwrap_or(0);
                let catalogs: Vec<String> = res
                    .rows
                    .into_iter()
                    .filter_map(|row| row.into_iter().nth(col_idx))
                    .filter_map(|v| match v {
                        Value::Null => None,
                        other => {
                            let s = other.to_string();
                            let trimmed = s.trim();
                            (!trimmed.is_empty()
                                && !trimmed.eq_ignore_ascii_case("system")
                                && !trimmed.eq_ignore_ascii_case("__databricks_internal"))
                            .then(|| trimmed.to_string())
                        }
                    })
                    .collect();
                if catalogs.is_empty() {
                    Ok(vec!["hive_metastore".to_string()])
                } else {
                    Ok(catalogs)
                }
            }
            Err(e @ (MantaError::Cancelled | MantaError::Auth(_) | MantaError::Connection(_))) => Err(e),
            Err(_) => Ok(vec!["hive_metastore".to_string()]),
        }
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        self.ensure_open()?;
        let (obj_catalog, schema_opt, table_opt) = match object {
            Some(obj) => {
                let (c, s, t) = split_object(obj);
                (c, s, Some(t))
            }
            None => (None, None, None),
        };
        let catalog = obj_catalog
            .map(str::to_string)
            .or_else(|| self.effective_catalog(database).map(str::to_string))
            .ok_or_else(|| MantaError::Driver("no Databricks catalog selected".into()))?;

        let summary = match self
            .get_schema_unity_catalog(&catalog, schema_opt, table_opt)
            .await
        {
            Ok(s) => s,
            Err(e @ (MantaError::Cancelled | MantaError::Auth(_) | MantaError::Connection(_))) => return Err(e),
            Err(_) => {
                self.get_schema_hive_fallback(&catalog, schema_opt, table_opt)
                    .await?
            }
        };

        if let Some(o) = object
            && summary.objects.is_empty()
        {
            return Err(MantaError::Driver(format!("object not found: {o}")));
        }

        Ok(summary)
    }

    async fn view_definition(
        &self,
        database: &str,
        schema: Option<&str>,
        name: &str,
    ) -> Result<Option<String>> {
        self.ensure_open()?;
        let (obj_cat, split_schema, bare_name) = match clean_opt(schema) {
            Some(s) => (None, Some(s), name.trim()),
            None => {
                let (c, s, n) = split_object(name);
                (c, s.or(self.default_schema.as_deref()), n)
            }
        };
        let catalog = obj_cat
            .or_else(|| self.effective_catalog(database))
            .ok_or_else(|| MantaError::Driver("no Databricks catalog selected".into()))?;
        let quoted_cat = quote_ident(EngineKind::Databricks, &catalog.replace('\0', ""));
        let schema_clause = match split_schema {
            Some(s) => format!(
                " AND lower(table_schema) = lower({})",
                quote_sql_string(s)
            ),
            None => String::new(),
        };
        let sql = format!(
            "SELECT view_definition \
             FROM {quoted_cat}.`information_schema`.`views` \
             WHERE lower(table_name) = lower({}){schema_clause}",
            quote_sql_string(bare_name)
        );
        match self
            .execute_read_internal(Some(catalog), split_schema, &sql, Some(1))
            .await
        {
            Ok(res) => Ok(res.rows.first().and_then(|row| row.first()).and_then(|v| {
                match v {
                    Value::Null => None,
                    other => {
                        let s = other.to_string();
                        let trimmed = s.trim();
                        (!trimmed.is_empty()).then(|| trimmed.to_string())
                    }
                }
            })),
            Err(e @ (MantaError::Cancelled | MantaError::Auth(_) | MantaError::Connection(_))) => Err(e),
            Err(_) => Ok(None),
        }
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        self.ensure_open()?;
        let (obj_cat, split_schema, table) = split_object(&req.object);
        let schema = split_schema.or(self.default_schema.as_deref());
        let catalog = obj_cat.or_else(|| self.effective_catalog(database));
        let (page_sql, count_sql) = build_databricks_page_sql(catalog, schema, table, &req);

        // Layer 2 read safety guard: classify both statements BEFORE any HTTP POST.
        Self::validate_read_query(&page_sql)?;
        Self::validate_read_query(&count_sql)?;

        let mut page = self
            .execute_statement_with_fallback(catalog, schema, &page_sql, None, true)
            .await?;

        if let Ok(cnt) = self
            .execute_statement(catalog, schema, &count_sql, Some(1), "INLINE")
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
        self.execute_read_internal(catalog, self.default_schema.as_deref(), query, limit)
            .await
    }

    async fn stream_read(
        &self,
        database: &str,
        source: ReadSource,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        self.ensure_open()?;
        let (sql, catalog, schema) = match source {
            ReadSource::Query(sql) => (
                sql,
                self.effective_catalog(database).map(str::to_string),
                self.default_schema.clone(),
            ),
            ReadSource::Object {
                object,
                filter,
                sort,
            } => {
                let (obj_cat, split_schema, table) = split_object(&object);
                let schema = split_schema
                    .or(self.default_schema.as_deref())
                    .map(str::to_string);
                let catalog = obj_cat
                    .map(str::to_string)
                    .or_else(|| self.effective_catalog(database).map(str::to_string));
                (
                    build_databricks_select_sql(
                        catalog.as_deref(),
                        schema.as_deref(),
                        table,
                        filter.as_deref(),
                        &sort,
                    ),
                    catalog,
                    schema,
                )
            }
        };
        Self::validate_read_query(&sql)?;
        let clean = Self::prepare_statement_sql(&sql)?;
        self.stream_statement(catalog.as_deref(), schema.as_deref(), clean, batch, tx)
            .await
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let catalog = self.effective_catalog(database);
        self.execute_write_internal(catalog, self.default_schema.as_deref(), statement)
            .await
    }

    async fn apply_edits(&self, _database: &str, _table: &str, _edits: &[CellEdit]) -> Result<u64> {
        Err(MantaError::Unsupported(
            "Databricks SQL does not support inline cell editing; use the Query editor instead"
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
            "Databricks SQL does not support transactional row mutations; use the Query editor instead"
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
                "Databricks SQL Statement Execution API is stateless across HTTP requests and does not support single-transaction row import; disable single_transaction"
                    .into(),
            ));
        }
        if plan.on_error == RowErrorPolicy::Rollback {
            return Err(MantaError::Unsupported(
                "Databricks SQL Statement Execution API does not support rollback row-import policy; use StopKeep or Skip"
                    .into(),
            ));
        }
        if plan.columns.is_empty() {
            return Err(MantaError::QueryRejected(
                "import requires at least one column".into(),
            ));
        }

        let (obj_cat, split_schema, table) = split_object(&plan.target_table);
        let schema = split_schema.or(self.default_schema.as_deref());
        let catalog = obj_cat.or_else(|| self.effective_catalog(database));

        if let Some(ddl) = &plan.create_table_sql {
            self.execute_write_internal(catalog, schema, ddl).await?;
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
                let batch_ok = match build_databricks_batch_insert_sql(
                    catalog,
                    schema,
                    table,
                    &plan.columns,
                    &row_slices,
                ) {
                    Ok(batch_sql) if batch_sql.len() <= IMPORT_BATCH_MAX_SQL_BYTES => {
                        match self
                            .execute_write_internal(catalog, schema, &batch_sql)
                            .await
                        {
                            Ok(_) => true,
                            Err(
                                e @ (MantaError::Auth(_)
                                | MantaError::Connection(_)
                                | MantaError::Cancelled),
                            ) => return Err(e),
                            Err(_) => false,
                        }
                    }
                    Ok(_) | Err(_) => false,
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
                    let row_res = match build_databricks_batch_insert_sql(
                        catalog,
                        schema,
                        table,
                        &plan.columns,
                        &[row.values.as_slice()],
                    ) {
                        Ok(one_sql) => self.execute_write_internal(catalog, schema, &one_sql).await,
                        Err(e) => Err(e),
                    };
                    match row_res {
                        Ok(_) => {
                            step_ok += 1;
                            inserted += 1;
                            last_rn = row.row_number;
                        }
                        Err(
                            e @ (MantaError::Auth(_)
                            | MantaError::Connection(_)
                            | MantaError::Cancelled),
                        ) => return Err(e),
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
                                    if step_ok > 0 && plan.on_error == RowErrorPolicy::StopKeep {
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
                "Databricks SQL Statement Execution API is stateless across HTTP requests and does not support single-transaction SQL import; disable single_transaction"
                    .into(),
            ));
        }

        let catalog = self.effective_catalog(database);
        let schema = self.default_schema.as_deref();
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
                    match self.execute_write_internal(catalog, schema, &sql).await {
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
                "Databricks SQL Statement Execution API does not support multi-statement transaction wrapping; run scripts without wrap_tx"
                    .into(),
            ));
        }
        if statements.is_empty() {
            return Ok(ScriptRunResult::default());
        }

        let catalog = self.effective_catalog(database);
        let schema = self.default_schema.as_deref();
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
                .execute_statement(catalog, schema, clean, row_limit, "INLINE")
                .await
                .map_err(|e| match e {
                    MantaError::Cancelled | MantaError::Auth(_) | MantaError::Connection(_) => e,
                    other => MantaError::Driver(format!("Statement #{stmt_num} failed: {other}")),
                })?;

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
        for (stmt_id, done_flag) in active {
            if !done_flag.swap(true, Ordering::SeqCst) {
                send_databricks_cancel(
                    &self.client.http,
                    &self.client.auth,
                    &stmt_id,
                    &self.client.cancels_fired,
                )
                .await;
            }
        }
        Ok(())
    }
}

// ============================================================================
// Authentication (PAT, OAuth M2M client_credentials, OAuth U2M PKCE)
// ============================================================================

struct CachedToken {
    access_token: String,
    expires_at: i64,
}

impl fmt::Debug for CachedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedToken")
            .field("access_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

enum DatabricksAuth {
    Pat {
        token: String,
    },
    OAuthM2m {
        client_id: String,
        client_secret: String,
        token_url: String,
        cached: tokio::sync::Mutex<Option<CachedToken>>,
    },
    OAuthU2mPkce {
        session: Arc<OAuthSession>,
        provider: OAuthProviderConfig,
    },
}

impl fmt::Debug for DatabricksAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pat { .. } => f
                .debug_struct("Pat")
                .field("token", &"<redacted>")
                .finish(),
            Self::OAuthM2m {
                client_id,
                token_url,
                ..
            } => f
                .debug_struct("OAuthM2m")
                .field("client_id", client_id)
                .field("client_secret", &"<redacted>")
                .field("token_url", token_url)
                .field("cached", &"<redacted>")
                .finish(),
            Self::OAuthU2mPkce { provider, .. } => f
                .debug_struct("OAuthU2mPkce")
                .field("provider", provider)
                .field("session", &"<redacted>")
                .finish(),
        }
    }
}

#[derive(Deserialize)]
struct M2mTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

impl DatabricksAuth {
    async fn resolve(
        http: &MantaHttpClient,
        opts: &ExtractedDatabricksOptions,
        secrets: &ResolvedSecrets,
        token_persist: Option<TokenPersistFn>,
        token_url_override: Option<&str>,
    ) -> Result<Self> {
        match opts.auth_mode {
            DatabricksAuthMode::Pat => {
                let raw = secrets
                    .access_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        MantaError::Auth(
                            "Databricks PAT authentication requires an access token".into(),
                        )
                    })?;
                validate_token_header_value("PAT", raw)?;
                Ok(Self::Pat {
                    token: raw.to_string(),
                })
            }
            DatabricksAuthMode::OAuthM2m => {
                let client_id = clean_opt(opts.oauth_client_id.as_deref())
                    .ok_or_else(|| {
                        MantaError::Auth(
                            "Databricks OAuth M2M authentication requires an OAuth Client ID"
                                .into(),
                        )
                    })?
                    .to_string();
                let client_secret = secrets
                    .client_secret
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        MantaError::Auth(
                            "Databricks OAuth M2M authentication requires an OAuth Client Secret"
                                .into(),
                        )
                    })?
                    .to_string();
                validate_token_header_value("OAuth Client ID", &client_id)?;
                validate_token_header_value("OAuth Client Secret", &client_secret)?;

                let token_url = match clean_opt(token_url_override) {
                    Some(u) => {
                        validate_endpoint_url(u)?;
                        u.to_string()
                    }
                    None => http.url("/oidc/v1/token"),
                };

                Ok(Self::OAuthM2m {
                    client_id,
                    client_secret,
                    token_url,
                    cached: tokio::sync::Mutex::new(None),
                })
            }
            DatabricksAuthMode::OAuthU2mPkce => {
                let mut provider = OAuthProviderConfig::discover_databricks(
                    http,
                    http.base_url(),
                    opts.oauth_client_id.as_deref(),
                    secrets.client_secret.as_deref(),
                    opts.oauth_redirect_port,
                )
                .await?;
                if let Some(u) = clean_opt(token_url_override) {
                    validate_endpoint_url(u)?;
                    provider.token_url = u.to_string();
                }
                let session = Arc::new(OAuthSession::from_secrets(secrets, token_persist)?);
                Ok(Self::OAuthU2mPkce { session, provider })
            }
        }
    }

    async fn bearer_token(&self, http: &MantaHttpClient) -> Result<String> {
        match self {
            Self::Pat { token } => Ok(token.clone()),
            Self::OAuthM2m {
                client_id,
                client_secret,
                token_url,
                cached,
            } => {
                let mut guard = cached.lock().await;
                let now = now_unix_secs();
                if let Some(c) = guard.as_ref()
                    && now.saturating_add(REFRESH_LEEWAY_SECS) < c.expires_at
                {
                    return Ok(c.access_token.clone());
                }
                let fresh =
                    fetch_m2m_token(http, token_url, client_id, client_secret).await?;
                let tok = fresh.access_token.clone();
                *guard = Some(fresh);
                Ok(tok)
            }
            Self::OAuthU2mPkce { session, provider } => {
                session.valid_access_token(http, provider).await
            }
        }
    }

    async fn refresh_on_unauthorized(
        &self,
        http: &MantaHttpClient,
        failed_token: &str,
    ) -> Result<Option<String>> {
        match self {
            Self::Pat { .. } => Ok(None),
            Self::OAuthM2m {
                client_id,
                client_secret,
                token_url,
                cached,
            } => {
                let mut guard = cached.lock().await;
                let now = now_unix_secs();
                if let Some(c) = guard.as_ref()
                    && c.access_token != failed_token
                    && now.saturating_add(REFRESH_LEEWAY_SECS) < c.expires_at
                {
                    return Ok(Some(c.access_token.clone()));
                }
                let fresh =
                    fetch_m2m_token(http, token_url, client_id, client_secret).await?;
                let tok = fresh.access_token.clone();
                *guard = Some(fresh);
                Ok(Some(tok))
            }
            Self::OAuthU2mPkce { session, provider } => session
                .refresh_after_unauthorized(http, provider, failed_token)
                .await
                .map(Some),
        }
    }
}

async fn fetch_m2m_token(
    http: &MantaHttpClient,
    token_url: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<CachedToken> {
    let req = http
        .client()
        .post(token_url)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, CLIENT_USER_AGENT)
        .basic_auth(client_id, Some(client_secret))
        .form(&[
            ("grant_type", "client_credentials"),
            ("scope", "all-apis"),
        ]);
    let resp = http.send_bounded(req, false).await?;
    if !resp.is_success() {
        if let Ok(parsed) = resp.json::<M2mTokenResponse>()
            && let Some(err_code) = parsed.error.as_deref().and_then(|s| clean_opt(Some(s)))
        {
            let desc = parsed
                .error_description
                .as_deref()
                .map(sanitize_snippet)
                .filter(|s| !s.is_empty());
            let code_clean = sanitize_snippet(err_code);
            return Err(match desc {
                Some(d) => MantaError::Auth(format!(
                    "Databricks OAuth M2M token exchange failed ({code_clean}): {d}"
                )),
                None => MantaError::Auth(format!(
                    "Databricks OAuth M2M token exchange failed ({code_clean})"
                )),
            });
        }
        return Err(MantaError::Auth(format!(
            "Databricks OAuth M2M token exchange failed: HTTP {}",
            resp.status.as_u16()
        )));
    }

    let parsed: M2mTokenResponse = resp.json()?;
    if let Some(err_code) = parsed.error.as_deref().and_then(|s| clean_opt(Some(s))) {
        let desc = parsed
            .error_description
            .as_deref()
            .map(sanitize_snippet)
            .filter(|s| !s.is_empty());
        let code_clean = sanitize_snippet(err_code);
        return Err(match desc {
            Some(d) => MantaError::Auth(format!(
                "Databricks OAuth M2M token exchange rejected ({code_clean}): {d}"
            )),
            None => MantaError::Auth(format!(
                "Databricks OAuth M2M token exchange rejected ({code_clean})"
            )),
        });
    }

    let access_token = parsed
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            MantaError::Auth("Databricks OAuth M2M response missing `access_token`".into())
        })?
        .to_string();
    validate_token_header_value("OAuth M2M access token", &access_token)?;

    let ttl = i64::try_from(parsed.expires_in.unwrap_or(DEFAULT_TOKEN_EXPIRES_IN_SECS))
        .unwrap_or(i64::MAX);
    Ok(CachedToken {
        access_token,
        expires_at: now_unix_secs().saturating_add(ttl),
    })
}

// ============================================================================
// Statement Execution API Wire Types & HTTP Helpers
// ============================================================================

#[derive(Debug, Deserialize)]
struct StatementResponse {
    #[serde(default)]
    statement_id: Option<String>,
    #[serde(default)]
    status: Option<StatementStatus>,
    #[serde(default)]
    manifest: Option<StatementManifest>,
    #[serde(default)]
    result: Option<StatementResultData>,
    #[serde(default)]
    error_code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StatementStatus {
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: Option<StatementError>,
}

#[derive(Debug, Deserialize)]
struct StatementError {
    #[serde(default)]
    error_code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StatementManifest {
    #[serde(default)]
    schema: Option<ManifestSchema>,
    #[serde(default)]
    total_chunk_count: Option<usize>,
    #[serde(default)]
    truncated: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ManifestSchema {
    #[serde(default)]
    columns: Vec<ManifestColumn>,
}

#[derive(Debug, Deserialize)]
struct ManifestColumn {
    name: String,
    #[serde(default)]
    type_text: Option<String>,
    #[serde(default)]
    type_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StatementResultData {
    #[serde(default)]
    chunk_index: Option<usize>,
    #[serde(default)]
    next_chunk_index: Option<usize>,
    #[serde(default)]
    next_chunk_internal_link: Option<String>,
    #[serde(default)]
    data_array: Option<Vec<Vec<serde_json::Value>>>,
    #[serde(default)]
    external_links: Option<Vec<ExternalLink>>,
}

#[derive(Debug, Deserialize)]
struct ExternalLink {
    #[serde(default)]
    chunk_index: Option<usize>,
    #[serde(default)]
    external_link: Option<String>,
    #[serde(default)]
    next_chunk_index: Option<usize>,
    #[serde(default)]
    next_chunk_internal_link: Option<String>,
    #[serde(default)]
    http_headers: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone)]
struct ColumnSpec {
    info: ColumnInfo,
    type_name: String,
}

impl DatabricksClient {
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
            if resp.status == StatusCode::UNAUTHORIZED
                && attempt == 0
                && let Some(fresh) = self
                    .auth
                    .refresh_on_unauthorized(&self.http, &token)
                    .await?
            {
                token = fresh;
                continue;
            }
            return Ok(resp);
        }
        unreachable!("loop returns within two attempts")
    }

    async fn post_statement(
        &self,
        warehouse_id: &str,
        catalog: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        disposition: &str,
    ) -> Result<StatementResponse> {
        let mut payload = serde_json::Map::new();
        payload.insert(
            "warehouse_id".into(),
            serde_json::Value::String(warehouse_id.into()),
        );
        payload.insert("statement".into(), serde_json::Value::String(sql.into()));
        if let Some(cat) = catalog.and_then(|s| clean_opt(Some(s))) {
            payload.insert("catalog".into(), serde_json::Value::String(cat.into()));
        }
        if let Some(sch) = schema.and_then(|s| clean_opt(Some(s))) {
            payload.insert("schema".into(), serde_json::Value::String(sch.into()));
        }
        payload.insert(
            "wait_timeout".into(),
            serde_json::Value::String(DEFAULT_WAIT_TIMEOUT.into()),
        );
        payload.insert(
            "on_wait_timeout".into(),
            serde_json::Value::String("CONTINUE".into()),
        );
        payload.insert(
            "disposition".into(),
            serde_json::Value::String(disposition.into()),
        );
        payload.insert(
            "format".into(),
            serde_json::Value::String("JSON_ARRAY".into()),
        );

        let url = self.http.url("/api/2.0/sql/statements");
        let resp = self
            .send_authed(
                Method::POST,
                &url,
                Some(&serde_json::Value::Object(payload)),
                false,
            )
            .await?;
        decode_statement_http_response(resp, "Databricks statement execution failed")
    }

    async fn get_statement(&self, statement_id: &str) -> Result<StatementResponse> {
        validate_statement_id(statement_id)?;
        let url = self
            .http
            .url(&format!("/api/2.0/sql/statements/{statement_id}"));
        let resp = self.send_authed(Method::GET, &url, None, true).await?;
        decode_statement_http_response(resp, "Databricks statement status poll failed")
    }

    async fn get_result_chunk(
        &self,
        statement_id: &str,
        chunk_index: usize,
    ) -> Result<StatementResultData> {
        validate_statement_id(statement_id)?;
        let url = self.http.url(&format!(
            "/api/2.0/sql/statements/{statement_id}/result/chunks/{chunk_index}"
        ));
        let resp = self.send_authed(Method::GET, &url, None, true).await?;
        if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(databricks_auth_error(
                &resp,
                "Databricks result chunk authentication failed",
            ));
        }
        if !resp.is_success() {
            return Err(databricks_http_error(
                &resp,
                "Databricks result chunk fetch failed",
            ));
        }
        resp.json()
    }

    async fn download_external_chunk(
        &self,
        chunk_url: &str,
        http_headers: Option<&HashMap<String, String>>,
    ) -> Result<Vec<Vec<serde_json::Value>>> {
        validate_external_link_url(chunk_url, self.http.base_url())?;

        // Use dedicated no-redirect chunk_client with NO Databricks Authorization header!
        let mut req = self
            .chunk_client
            .get(chunk_url)
            .header(ACCEPT, "application/json, application/octet-stream");

        if let Some(hdrs) = http_headers {
            for (k, v) in hdrs {
                let trimmed_k = k.trim();
                let lower = trimmed_k.to_ascii_lowercase();
                // NEVER forward Authorization, Proxy-Authorization, Cookie, or Host to presigned cloud storage URLs.
                if matches!(
                    lower.as_str(),
                    "authorization" | "proxy-authorization" | "cookie" | "host"
                ) {
                    continue;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(trimmed_k.as_bytes()),
                    HeaderValue::from_str(v.trim()),
                ) {
                    req = req.header(name, val);
                }
            }
        }

        let mut resp = req.send().await.map_err(|e| {
            MantaError::Connection(format!(
                "Databricks external chunk download failed: {}",
                sanitize_reqwest_error(e)
            ))
        })?;

        if !resp.status().is_success() {
            return Err(MantaError::Driver(format!(
                "Databricks external chunk HTTP {}",
                resp.status().as_u16()
            )));
        }

        if let Some(len) = resp.content_length()
            && len > self.max_chunk_bytes as u64
        {
            return Err(MantaError::Driver(format!(
                "Databricks external chunk exceeded {} byte safety limit",
                self.max_chunk_bytes
            )));
        }

        // `reqwest` with the `gzip` feature transparently decompresses `Content-Encoding: gzip`
        // streams as `resp.chunk().await` yields decompressed bytes, so this cap enforces the
        // 128 MiB limit on post-decompression output as well as plain responses.
        let mut body = Vec::new();
        while let Some(part) = resp.chunk().await.map_err(|e| {
            MantaError::Driver(format!(
                "Databricks external chunk stream error: {}",
                sanitize_reqwest_error(e)
            ))
        })? {
            let Some(new_len) = body.len().checked_add(part.len()) else {
                return Err(MantaError::Driver(format!(
                    "Databricks external chunk exceeded {} byte safety limit",
                    self.max_chunk_bytes
                )));
            };
            if new_len > self.max_chunk_bytes {
                return Err(MantaError::Driver(format!(
                    "Databricks external chunk exceeded {} byte safety limit",
                    self.max_chunk_bytes
                )));
            }
            body.extend_from_slice(&part);
        }

        if body.is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_slice::<Vec<Vec<serde_json::Value>>>(&body).map_err(|e| {
            MantaError::Driver(format!("failed to decode Databricks external JSON_ARRAY chunk: {e}"))
        })
    }

    fn arm_cancel(&self, statement_id: &str) -> Result<(Arc<AtomicBool>, AsyncCancelGuard)> {
        validate_statement_id(statement_id)?;
        let done_flag = Arc::new(AtomicBool::new(false));
        {
            self.active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(statement_id.to_string(), done_flag.clone());
        }
        let guard = self.make_cancel_guard(statement_id, done_flag.clone());
        Ok((done_flag, guard))
    }

    fn make_cancel_guard(
        &self,
        statement_id: &str,
        done_flag: Arc<AtomicBool>,
    ) -> AsyncCancelGuard {
        let http = self.http.clone();
        let auth = self.auth.clone();
        let id = statement_id.to_string();
        let active_queries = self.active_queries.clone();
        let cancels_fired = self.cancels_fired.clone();
        AsyncCancelGuard::new(move || async move {
            active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            if !done_flag.swap(true, Ordering::SeqCst) {
                send_databricks_cancel(&http, &auth, &id, &cancels_fired).await;
            }
        })
    }

    fn untrack(&self, statement_id: &str, done_flag: &AtomicBool) {
        done_flag.store(true, Ordering::SeqCst);
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(statement_id);
    }

    fn claim_cancel(&self, statement_id: &str, done_flag: &AtomicBool) -> bool {
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(statement_id);
        !done_flag.swap(true, Ordering::SeqCst)
    }
}

async fn send_databricks_cancel(
    http: &MantaHttpClient,
    auth: &DatabricksAuth,
    statement_id: &str,
    cancels_fired: &AtomicU64,
) {
    if validate_statement_id(statement_id).is_err() {
        return;
    }
    cancels_fired.fetch_add(1, Ordering::SeqCst);
    let Ok(token) = auth.bearer_token(http).await else {
        return;
    };
    let url = http.url(&format!("/api/2.0/sql/statements/{statement_id}/cancel"));
    let req = http
        .client()
        .post(url)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, CLIENT_USER_AGENT)
        .bearer_auth(token);
    let _ = http.send_bounded(req, false).await;
}

fn decode_statement_http_response(
    resp: HttpResponse,
    context: &str,
) -> Result<StatementResponse> {
    if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(databricks_auth_error(&resp, context));
    }
    if !resp.is_success() {
        return Err(databricks_http_error(&resp, context));
    }
    resp.json()
}

fn databricks_auth_error(resp: &HttpResponse, context: &str) -> MantaError {
    if let Ok(parsed) = resp.json::<StatementResponse>() {
        let code = parsed
            .error_code
            .as_deref()
            .and_then(|s| clean_opt(Some(s)))
            .map(sanitize_snippet);
        let msg = parsed
            .message
            .as_deref()
            .and_then(|s| clean_opt(Some(s)))
            .map(sanitize_snippet);
        let full = match (code, msg) {
            (Some(c), Some(m)) => format!("{context} ({c}): {m}"),
            (None, Some(m)) => format!("{context}: {m}"),
            (Some(c), None) => format!("{context} ({c})"),
            (None, None) => format!("{context}: HTTP {}", resp.status.as_u16()),
        };
        return MantaError::Auth(full);
    }
    MantaError::Auth(format!("{context}: HTTP {}", resp.status.as_u16()))
}

fn databricks_http_error(resp: &HttpResponse, context: &str) -> MantaError {
    if let Ok(parsed) = resp.json::<StatementResponse>()
        && (parsed.message.is_some() || parsed.error_code.is_some())
    {
        let code = parsed
            .error_code
            .as_deref()
            .and_then(|s| clean_opt(Some(s)))
            .map(sanitize_snippet);
        let msg = parsed
            .message
            .as_deref()
            .and_then(|s| clean_opt(Some(s)))
            .map(sanitize_snippet);
        let full = match (code, msg) {
            (Some(c), Some(m)) => format!("{context} ({c}): {m}"),
            (None, Some(m)) => format!("{context}: {m}"),
            (Some(c), None) => format!("{context} ({c})"),
            (None, None) => format!("{context}: HTTP {}", resp.status.as_u16()),
        };
        return MantaError::Driver(full);
    }
    let snippet = sanitize_snippet(&resp.text_lossy());
    MantaError::Driver(format!(
        "{context} (HTTP {}): {}",
        resp.status.as_u16(),
        if snippet.is_empty() {
            "empty error response".to_string()
        } else {
            snippet
        }
    ))
}

fn is_state_in_progress(state: &str) -> bool {
    state.eq_ignore_ascii_case("PENDING") || state.eq_ignore_ascii_case("RUNNING")
}

fn check_terminal_statement_status(resp: &StatementResponse) -> Result<()> {
    let Some(status) = resp.status.as_ref() else {
        return Ok(());
    };
    let state = status.state.trim();
    if state.is_empty() || state.eq_ignore_ascii_case("SUCCEEDED") {
        return Ok(());
    }
    if state.eq_ignore_ascii_case("CANCELED") || state.eq_ignore_ascii_case("CANCELLED") {
        return Err(MantaError::Cancelled);
    }
    if state.eq_ignore_ascii_case("CLOSED") {
        return Err(MantaError::Driver(
            "Databricks SQL statement was closed before results were retrieved".into(),
        ));
    }
    if state.eq_ignore_ascii_case("FAILED") {
        let code = status
            .error
            .as_ref()
            .and_then(|e| e.error_code.as_deref())
            .and_then(|s| clean_opt(Some(s)))
            .map(sanitize_snippet);
        let msg = status
            .error
            .as_ref()
            .and_then(|e| e.message.as_deref())
            .and_then(|s| clean_opt(Some(s)))
            .map(sanitize_snippet);
        let full = match (code.as_deref(), msg.as_deref()) {
            (Some(c), Some(m)) => format!("Databricks SQL error ({c}): {m}"),
            (None, Some(m)) => format!("Databricks SQL error: {m}"),
            (Some(c), None) => format!("Databricks SQL error ({c})"),
            (None, None) => "Databricks SQL statement failed".to_string(),
        };
        if code
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("UNAUTHENTICATED") || c.eq_ignore_ascii_case("PERMISSION_DENIED"))
        {
            return Err(MantaError::Auth(full));
        }
        return Err(MantaError::Driver(full));
    }
    Err(MantaError::Driver(format!(
        "Databricks SQL statement entered unexpected state: {}",
        sanitize_snippet(state)
    )))
}

fn is_inline_size_limit_error(err: &MantaError) -> bool {
    match err {
        MantaError::Driver(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.contains("inline_results_too_large")
                || (lower.contains("inline") && lower.contains("exceed") && lower.contains("size"))
                || lower.contains("disposition=external_links")
                || lower.contains("use external_links")
        }
        _ => false,
    }
}

fn has_pending_chunks_or_external_links(resp: &StatementResponse) -> bool {
    if resp
        .manifest
        .as_ref()
        .and_then(|m| m.total_chunk_count)
        .is_some_and(|c| c > 1)
    {
        return true;
    }
    if let Some(res) = resp.result.as_ref() {
        if res.next_chunk_index.is_some() || res.next_chunk_internal_link.is_some() {
            return true;
        }
        if res
            .external_links
            .as_ref()
            .is_some_and(|links| !links.is_empty())
        {
            return true;
        }
    }
    false
}

fn resolve_next_chunk_index(
    explicit_next: Option<usize>,
    internal_link: Option<&str>,
    highest_seen: Option<usize>,
    total_chunks: usize,
) -> Result<Option<usize>> {
    let candidate = if let Some(idx) = explicit_next {
        Some(idx)
    } else if let Some(link) = internal_link.and_then(|s| clean_opt(Some(s))) {
        parse_chunk_index_from_internal_link(link)?
    } else {
        let next = highest_seen.map_or(0, |i| i.saturating_add(1));
        (next < total_chunks && total_chunks > 1).then_some(next)
    };

    if let Some(next_idx) = candidate {
        if let Some(prev) = highest_seen
            && next_idx <= prev
        {
            return Ok(None);
        }
        Ok(Some(next_idx))
    } else {
        Ok(None)
    }
}

fn parse_chunk_index_from_internal_link(link: &str) -> Result<Option<usize>> {
    let trimmed = link.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return Err(MantaError::Driver(
            "Databricks next_chunk_internal_link contains invalid characters".into(),
        ));
    }
    let path = trimmed.split(['?', '#']).next().unwrap_or("");
    if let Some(rest) = path.rsplit_once("/result/chunks/") {
        let idx = rest.1.trim_end_matches('/').parse::<usize>().map_err(|_| {
            MantaError::Driver("Databricks next_chunk_internal_link has invalid chunk index".into())
        })?;
        return Ok(Some(idx));
    }
    Err(MantaError::Driver(
        "Databricks next_chunk_internal_link has unexpected path format".into(),
    ))
}

// ============================================================================
// Typed Value Decoding (Databricks JSON_ARRAY -> Value)
// ============================================================================

fn manifest_columns(manifest: Option<&StatementManifest>) -> Vec<ColumnSpec> {
    manifest
        .and_then(|m| m.schema.as_ref())
        .map(|s| {
            s.columns
                .iter()
                .map(|c| {
                    let type_name = c
                        .type_name
                        .as_deref()
                        .and_then(|t| clean_opt(Some(t)))
                        .or_else(|| c.type_text.as_deref().and_then(|t| clean_opt(Some(t))))
                        .unwrap_or("")
                        .to_string();
                    let display_type = c
                        .type_text
                        .as_deref()
                        .and_then(|t| clean_opt(Some(t)))
                        .unwrap_or(&type_name)
                        .to_string();
                    ColumnSpec {
                        info: ColumnInfo {
                            name: c.name.clone(),
                            data_type: display_type,
                            nullable: true,
                            ..Default::default()
                        },
                        type_name,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn append_rows(
    col_specs: &[ColumnSpec],
    raw_rows: Vec<Vec<serde_json::Value>>,
    limit: Option<usize>,
    out: &mut Vec<Vec<Value>>,
    truncated: &mut bool,
) {
    for raw_row in raw_rows {
        if let Some(lim) = limit
            && out.len() >= lim
        {
            *truncated = true;
            break;
        }
        out.push(decode_row(col_specs, raw_row));
    }
}

async fn emit_stream_rows(
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
    col_specs: &[ColumnSpec],
    raw_rows: Vec<Vec<serde_json::Value>>,
    batch_size: usize,
    pending: &mut Vec<Vec<Value>>,
    sent: &mut u64,
) -> bool {
    for raw_row in raw_rows {
        pending.push(decode_row(col_specs, raw_row));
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

fn decode_row(col_specs: &[ColumnSpec], raw_row: Vec<serde_json::Value>) -> Vec<Value> {
    raw_row
        .into_iter()
        .enumerate()
        .map(|(i, cell)| {
            let type_name = col_specs.get(i).map(|c| c.type_name.as_str()).unwrap_or("");
            decode_cell(type_name, cell)
        })
        .collect()
}

fn normalize_type_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .split(['(', '<', ' '])
        .next()
        .unwrap_or(trimmed)
}

fn decode_cell(type_name: &str, cell: serde_json::Value) -> Value {
    if cell.is_null() {
        return Value::Null;
    }
    let base_type = normalize_type_name(type_name).to_ascii_uppercase();
    match base_type.as_str() {
        "BYTE" | "TINYINT" | "SHORT" | "SMALLINT" | "INT" | "INTEGER" | "LONG" | "BIGINT" => {
            match &cell {
                serde_json::Value::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        Value::Int(i)
                    } else {
                        Value::Text(n.to_string())
                    }
                }
                serde_json::Value::String(s) => match s.trim().parse::<i64>() {
                    Ok(i) => Value::Int(i),
                    Err(_) => Value::Text(s.clone()),
                },
                other => Value::Text(other.to_string()),
            }
        }
        "FLOAT" | "REAL" | "DOUBLE" => match &cell {
            serde_json::Value::Number(n) => match n.as_f64() {
                Some(f) => Value::Float(f),
                None => Value::Text(n.to_string()),
            },
            serde_json::Value::String(s) => match parse_databricks_float(s) {
                Some(f) => Value::Float(f),
                None => Value::Text(s.clone()),
            },
            other => Value::Text(other.to_string()),
        },
        "BOOLEAN" | "BOOL" => match &cell {
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => Value::Bool(true),
                "false" | "0" => Value::Bool(false),
                _ => Value::Text(s.clone()),
            },
            other => Value::Text(other.to_string()),
        },
        "BINARY" => match &cell {
            serde_json::Value::String(s) => match decode_base64_standard(s) {
                Ok(bytes) => Value::Bytes(bytes),
                Err(()) => Value::Text(s.clone()),
            },
            other => Value::Text(other.to_string()),
        },
        "ARRAY" | "MAP" | "STRUCT" | "VARIANT" => match cell {
            serde_json::Value::String(s) => match serde_json::from_str::<serde_json::Value>(&s) {
                Ok(parsed) => Value::Json(parsed),
                Err(_) => Value::Text(s),
            },
            other => Value::Json(other),
        },
        // DECIMAL, STRING, CHAR, VARCHAR, DATE, TIMESTAMP, TIMESTAMP_NTZ, INTERVAL, and unknown
        _ => match cell {
            serde_json::Value::String(s) => Value::Text(s),
            other => Value::Text(other.to_string()),
        },
    }
}

fn parse_databricks_float(s: &str) -> Option<f64> {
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

fn infer_rows_affected(columns: &[ColumnInfo], rows: &[Vec<Value>]) -> u64 {
    if columns.len() == 1
        && rows.len() == 1
        && matches!(
            columns[0].name.to_ascii_lowercase().as_str(),
            "num_affected_rows"
                | "num_inserted_rows"
                | "num_updated_rows"
                | "num_deleted_rows"
        )
    {
        return match rows[0].first() {
            Some(Value::Int(i)) if *i >= 0 => *i as u64,
            Some(Value::Text(s)) => s.trim().parse::<u64>().unwrap_or(0),
            _ => 0,
        };
    }
    0
}

// ============================================================================
// Configuration Extraction, Host/Warehouse/Statement Validation, SSRF Guard
// ============================================================================

fn extract_databricks_options(cfg: &ConnectionConfig) -> Result<ExtractedDatabricksOptions> {
    match cfg.engine_options.as_ref() {
        Some(EngineOptions::Databricks {
            workspace_host,
            http_path,
            catalog,
            schema,
            auth_mode,
            oauth_client_id,
            oauth_redirect_port,
        }) => Ok(ExtractedDatabricksOptions {
            workspace_host: workspace_host.clone(),
            http_path: http_path.clone(),
            catalog: catalog.clone(),
            schema: schema.clone(),
            auth_mode: *auth_mode,
            oauth_client_id: oauth_client_id.clone(),
            oauth_redirect_port: *oauth_redirect_port,
        }),
        Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::Redshift { .. }
            | EngineOptions::TrinoPresto { .. }
            | EngineOptions::Druid { .. }
            | EngineOptions::Pinot { .. }
            | EngineOptions::Snowflake { .. }
            | EngineOptions::BigQuery { .. }
            | EngineOptions::Athena { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        ) => Err(MantaError::Connection(
            "DatabricksDriver requires Databricks engine options".into(),
        )),
        None => Err(MantaError::Connection(
            "Databricks connection requires EngineOptions::Databricks".into(),
        )),
    }
}

fn normalize_workspace_host(raw: &str) -> Result<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MantaError::Connection(
            "Databricks workspace_host cannot be empty".into(),
        ));
    }
    if trimmed
        .bytes()
        .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return Err(MantaError::Connection(
            "Databricks workspace_host contains whitespace or control characters".into(),
        ));
    }

    let lower_prefix = trimmed.get(..8).unwrap_or("");
    let without_scheme = if lower_prefix.eq_ignore_ascii_case("https://") {
        &trimmed[8..]
    } else if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        return Err(MantaError::Connection(
            "Databricks workspace_host must use https:// (or omit scheme)".into(),
        ));
    } else if trimmed.contains("://") {
        return Err(MantaError::Connection(
            "Databricks workspace_host has an unsupported URL scheme".into(),
        ));
    } else {
        trimmed
    };

    let stripped = without_scheme.trim_end_matches('/');
    if stripped.is_empty()
        || stripped
            .bytes()
            .any(|b| matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#'))
    {
        return Err(MantaError::Connection(
            "Databricks workspace_host must be a bare host without userinfo, path, query, or fragment"
                .into(),
        ));
    }

    let parsed = Url::parse(&format!("https://{stripped}")).map_err(|e| {
        MantaError::Connection(format!("invalid Databricks workspace_host: {e}"))
    })?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return Err(MantaError::Connection(
            "Databricks workspace_host must not include userinfo, path, query, or fragment".into(),
        ));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| MantaError::Connection("Databricks workspace_host missing host".into()))?
        .to_string();
    Ok((host, parsed.port()))
}

fn resolve_endpoint(
    cfg: &ConnectionConfig,
    workspace_host: &str,
    base_url_override: Option<&str>,
) -> Result<ResolvedEndpoint> {
    // Always validate workspace_host even when a loopback override is used in tests.
    let (normalized_host, parsed_port) = normalize_workspace_host(workspace_host)?;

    if let Some(ovr) = clean_opt(base_url_override) {
        let parsed = Url::parse(ovr)
            .map_err(|e| MantaError::Connection(format!("invalid Databricks base URL: {e}")))?;
        let tls_enabled = match parsed.scheme() {
            "https" => true,
            "http" => {
                let h = parsed.host_str().unwrap_or("");
                if !is_loopback_host(h) {
                    return Err(MantaError::Connection(
                        "non-HTTPS Databricks base URL override is restricted to loopback hosts"
                            .into(),
                    ));
                }
                false
            }
            _ => {
                return Err(MantaError::Connection(
                    "Databricks base URL override must use http or https".into(),
                ));
            }
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(MantaError::Connection(
                "Databricks base URL override cannot contain embedded credentials".into(),
            ));
        }
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| {
                MantaError::Connection("Databricks base URL override missing host".into())
            })?
            .to_string();
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if tls_enabled {
                DEFAULT_DATABRICKS_PORT
            } else {
                80
            });
        return Ok(ResolvedEndpoint {
            remote_host: host,
            remote_port: port,
            tls_enabled,
        });
    }

    Ok(ResolvedEndpoint {
        remote_host: normalized_host,
        remote_port: parsed_port.or(cfg.port).unwrap_or(DEFAULT_DATABRICKS_PORT),
        // Preserve TLS when connecting to real Databricks workspace_host.
        tls_enabled: true,
    })
}

fn extract_warehouse_id(http_path: &str) -> Result<String> {
    let trimmed = http_path.trim();
    if trimmed.is_empty() {
        return Err(MantaError::Connection(
            "Databricks http_path cannot be empty (expected `/sql/1.0/warehouses/<id>`)".into(),
        ));
    }
    if trimmed.contains(['?', '#']) {
        return Err(MantaError::Connection(
            "Databricks http_path must not contain query or fragment characters".into(),
        ));
    }
    let cleaned = trimmed.trim_end_matches('/');
    let candidate = if let Some(id) = cleaned
        .strip_prefix("/sql/1.0/warehouses/")
        .or_else(|| cleaned.strip_prefix("sql/1.0/warehouses/"))
        .or_else(|| cleaned.strip_prefix("/sql/1.0/endpoints/"))
        .or_else(|| cleaned.strip_prefix("sql/1.0/endpoints/"))
    {
        id
    } else if !cleaned.contains('/') {
        cleaned
    } else {
        return Err(MantaError::Connection(
            "Databricks http_path must match `/sql/1.0/warehouses/<id>` (or `/sql/1.0/endpoints/<id>`)"
                .into(),
        ));
    };

    if candidate.is_empty()
        || candidate != candidate.trim()
        || !candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(MantaError::Connection(
            "Databricks warehouse_id extracted from http_path contains invalid characters".into(),
        ));
    }

    Ok(candidate.to_string())
}

fn validate_statement_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id != id.trim()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(MantaError::Driver(
            "Databricks statement_id contains invalid characters".into(),
        ));
    }
    Ok(())
}

fn validate_token_header_value(label: &str, value: &str) -> Result<()> {
    if value.is_empty() || value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MantaError::Auth(format!(
            "Databricks {label} contains invalid HTTP header characters"
        )));
    }
    Ok(())
}

fn build_chunk_client(tls: &manta_core::connection::TlsConfig) -> Result<Client> {
    let mut chunk_tls = tls.clone();
    chunk_tls.client_cert_path = None;
    chunk_tls.client_key_secret_ref = None;
    let mut chunk_tls_cfg = crate::tls::build_rustls_config(&chunk_tls, None)?;
    if chunk_tls_cfg.alpn_protocols.is_empty() {
        chunk_tls_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    }
    Client::builder()
        .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .use_preconfigured_tls(chunk_tls_cfg)
        .build()
        .map_err(|e| {
            MantaError::Connection(format!("failed to build Databricks chunk HTTP client: {e}"))
        })
}

fn validate_external_link_url(url: &str, base_url: &str) -> Result<()> {
    if url.is_empty()
        || url != url.trim()
        || url
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return Err(MantaError::Driver(
            "Databricks external chunk URL contains invalid characters".into(),
        ));
    }
    let parsed = Url::parse(url)
        .map_err(|e| MantaError::Driver(format!("invalid Databricks external chunk URL: {e}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.fragment().is_some()
    {
        return Err(MantaError::Driver(
            "rejected Databricks external chunk URL with userinfo or fragment".into(),
        ));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| MantaError::Driver("Databricks external chunk URL missing host".into()))?;
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    let base = Url::parse(base_url)
        .map_err(|e| MantaError::Connection(format!("invalid Databricks base URL: {e}")))?;
    let base_is_loopback = base.host_str().is_some_and(is_loopback_host);

    match parsed.scheme() {
        "http" if base.scheme() == "http" && base_is_loopback && is_loopback_host(&host_lower) => {
            Ok(())
        }
        "https" => {
            let same_origin = parsed.scheme() == base.scheme()
                && parsed.host_str().is_some_and(|h| {
                    base.host_str()
                        .is_some_and(|bh| h.eq_ignore_ascii_case(bh))
                })
                && parsed.port_or_known_default() == base.port_or_known_default();
            if same_origin {
                return Ok(());
            }
            if is_ip_literal(&host_lower) || is_loopback_host(&host_lower) {
                return Err(MantaError::Driver(
                    "rejected Databricks external chunk URL targeting IP or loopback host".into(),
                ));
            }
            if !is_recognized_cloud_storage_host(&host_lower) {
                return Err(MantaError::Driver(
                    "rejected Databricks external chunk URL with unrecognized cloud storage host"
                        .into(),
                ));
            }
            Ok(())
        }
        _ => Err(MantaError::Driver(
            "Databricks external chunk URL must use https:// on a recognized cloud storage host (or loopback http:// when using a loopback base URL)"
                .into(),
        )),
    }
}

fn is_ip_literal(host: &str) -> bool {
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    unbracketed.parse::<IpAddr>().is_ok()
}

fn has_dns_suffix(host: &str, suffix: &str) -> bool {
    host.ends_with(suffix) && host.len() > suffix.len()
}

fn is_recognized_cloud_storage_host(host: &str) -> bool {
    host == "storage.googleapis.com"
        || has_dns_suffix(host, ".storage.googleapis.com")
        || has_dns_suffix(host, ".amazonaws.com")
        || has_dns_suffix(host, ".amazonaws.com.cn")
        || has_dns_suffix(host, ".blob.core.windows.net")
        || has_dns_suffix(host, ".blob.core.chinacloudapi.cn")
        || has_dns_suffix(host, ".blob.core.usgovcloudapi.net")
        || has_dns_suffix(host, ".dfs.core.windows.net")
}

fn is_loopback_host(host: &str) -> bool {
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        ip.is_loopback()
    } else {
        host.eq_ignore_ascii_case("localhost")
    }
}

// ============================================================================
// SQL Helpers, Identifier Splitting & Base64 Decoding
// ============================================================================

fn clean_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn split_object(object: &str) -> (Option<&str>, Option<&str>, &str) {
    let parts: Vec<&str> = object
        .split('.')
        .map(|s| s.trim().trim_matches('`'))
        .filter(|s| !s.is_empty())
        .collect();
    match parts.as_slice() {
        [cat, sch, tbl] => (Some(*cat), Some(*sch), *tbl),
        [sch, tbl] => (None, Some(*sch), *tbl),
        [tbl] => (None, None, *tbl),
        _ => (None, None, object.trim()),
    }
}

fn quote_databricks_object(
    catalog: Option<&str>,
    schema: Option<&str>,
    table: &str,
) -> String {
    let qt = quote_ident(EngineKind::Databricks, &table.replace('\0', ""));
    match (clean_opt(catalog), clean_opt(schema)) {
        (Some(c), Some(s)) => format!(
            "{}.{}.{}",
            quote_ident(EngineKind::Databricks, &c.replace('\0', "")),
            quote_ident(EngineKind::Databricks, &s.replace('\0', "")),
            qt
        ),
        (None, Some(s)) => format!(
            "{}.{}",
            quote_ident(EngineKind::Databricks, &s.replace('\0', "")),
            qt
        ),
        (Some(_), None) | (None, None) => qt,
    }
}

fn build_databricks_select_sql(
    catalog: Option<&str>,
    schema: Option<&str>,
    table: &str,
    filter: Option<&str>,
    sort: &[SortSpec],
) -> String {
    let target = quote_databricks_object(catalog, schema, table);
    let mut sql = format!("SELECT * FROM {target}");
    if let Some(f) = clean_opt(filter) {
        let _ = write!(sql, " WHERE ({f})");
    }
    if !sort.is_empty() {
        sql.push_str(" ORDER BY ");
        for (i, s) in sort.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            let dir = match s.direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            let _ = write!(
                sql,
                "{} {dir}",
                quote_ident(EngineKind::Databricks, &s.column.replace('\0', ""))
            );
        }
    }
    sql
}

fn build_databricks_page_sql(
    catalog: Option<&str>,
    schema: Option<&str>,
    table: &str,
    req: &PageRequest,
) -> (String, String) {
    let target = quote_databricks_object(catalog, schema, table);
    let mut page_sql =
        build_databricks_select_sql(catalog, schema, table, req.filter.as_deref(), &req.sort);
    let _ = write!(page_sql, " LIMIT {} OFFSET {}", req.limit, req.offset);

    let mut count_sql = format!("SELECT COUNT(*) FROM {target}");
    if let Some(f) = clean_opt(req.filter.as_deref()) {
        let _ = write!(count_sql, " WHERE ({f})");
    }
    (page_sql, count_sql)
}

fn build_databricks_batch_insert_sql(
    catalog: Option<&str>,
    schema: Option<&str>,
    table: &str,
    columns: &[String],
    rows: &[&[Value]],
) -> Result<String> {
    let target = quote_databricks_object(catalog, schema, table);
    let col_list: Vec<String> = columns
        .iter()
        .map(|c| quote_ident(EngineKind::Databricks, &c.replace('\0', "")))
        .collect();
    let mut sql = format!("INSERT INTO {target} ({}) VALUES ", col_list.join(", "));
    for (r_idx, row) in rows.iter().enumerate() {
        if row.len() != columns.len() {
            return Err(MantaError::QueryRejected(format!(
                "row column count {} does not match target columns {}",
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
            sql.push_str(&value_to_databricks_literal(val)?);
        }
        sql.push(')');
    }
    Ok(sql)
}

fn value_to_databricks_literal(v: &Value) -> Result<String> {
    Ok(match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => {
            if *b {
                "TRUE".into()
            } else {
                "FALSE".into()
            }
        }
        Value::Int(i) => i.to_string(),
        Value::Float(f) => {
            if f.is_nan() {
                "CAST('NaN' AS DOUBLE)".into()
            } else if f.is_infinite() {
                if f.is_sign_positive() {
                    "CAST('Infinity' AS DOUBLE)".into()
                } else {
                    "CAST('-Infinity' AS DOUBLE)".into()
                }
            } else {
                format!("{f:?}")
            }
        }
        Value::Text(s) => quote_sql_string(s),
        Value::Bytes(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2 + 3);
            hex.push_str("X'");
            for b in bytes {
                let _ = write!(hex, "{b:02X}");
            }
            hex.push('\'');
            hex
        }
        Value::Json(j) => quote_sql_string(&j.to_string()),
    })
}

fn quote_sql_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        match ch {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => {}
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

fn parse_nullable_cell(val: &Value) -> bool {
    match val {
        Value::Bool(b) => *b,
        Value::Text(s) => !matches!(s.trim().to_ascii_uppercase().as_str(), "NO" | "FALSE" | "0"),
        _ => true,
    }
}

fn map_table_kind(table_type: &str) -> String {
    if table_type.to_ascii_uppercase().contains("VIEW") {
        "view".into()
    } else {
        "table".into()
    }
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
        let prefix: String = trimmed.chars().take(MAX_ERROR_SNIPPET_CHARS).collect();
        format!("{prefix}...")
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn decode_base64_standard(input: &str) -> std::result::Result<Vec<u8>, ()> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if !clean.len().is_multiple_of(4) {
        return Err(());
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (idx, chunk) in clean.as_chunks::<4>().0.iter().enumerate() {
        let is_last = (idx + 1) * 4 == clean.len();
        let a = b64_val(chunk[0]).ok_or(())?;
        let b = b64_val(chunk[1]).ok_or(())?;
        let c_pad = chunk[2] == b'=';
        let d_pad = chunk[3] == b'=';
        if (c_pad || d_pad) && !is_last {
            return Err(());
        }
        if c_pad && !d_pad {
            return Err(());
        }
        out.push((a << 2) | (b >> 4));
        if !c_pad {
            let c = b64_val(chunk[2]).ok_or(())?;
            out.push((b << 4) | (c >> 2));
            if !d_pad {
                let d = b64_val(chunk[3]).ok_or(())?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use manta_core::connection::{DatabricksAuthMode, EngineOptions, EnvTag};
    use manta_core::driver::{
        DataModel, DriverRegistry, ImportBatchMsg, ImportedRow, OAuthTokenSet, ReadBatch,
        ReadSource, RowErrorPolicy, RowImportPlan, SortDirection, SortSpec, SqlChunk, SqlStreamMsg,
        Value,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn test_ssh() -> Arc<SshTunnelManager> {
        Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-databricks-test-kh"),
        ))
    }

    fn databricks_cfg(auth_mode: DatabricksAuthMode) -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("dbx-test", EngineKind::Databricks, EnvTag::Local);
        cfg.engine_options = Some(EngineOptions::Databricks {
            workspace_host: "adb-1234567890.12.azuredatabricks.net".into(),
            http_path: "/sql/1.0/warehouses/abc123".into(),
            catalog: Some("main".into()),
            schema: Some("default".into()),
            auth_mode,
            oauth_client_id: match auth_mode {
                DatabricksAuthMode::OAuthM2m => Some("sp-client-id".into()),
                DatabricksAuthMode::OAuthU2mPkce => Some("custom-u2m-client".into()),
                DatabricksAuthMode::Pat => None,
            },
            oauth_redirect_port: Some(8020),
        });
        cfg
    }

    /// Minimal RFC 1952 gzip encoder using a DEFLATE stored block (no external crates required).
    fn gzip_stored_block(data: &[u8]) -> Vec<u8> {
        assert!(data.len() <= u16::MAX as usize);
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        crc = !crc;

        let len = data.len() as u16;
        let nlen = !len;
        let mut out = Vec::with_capacity(data.len() + 23);
        // GZIP header (10 bytes)
        out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff]);
        // Final stored DEFLATE block: BFINAL=1, BTYPE=00 => 0x01
        out.push(0x01);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(data);
        // GZIP trailer: CRC32 + ISIZE
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out
    }

    struct RawHttpRequest {
        method: String,
        target: String,
        headers: HashMap<String, String>,
        body: String,
    }

    async fn read_http_request(stream: &mut (impl AsyncReadExt + Unpin)) -> Option<RawHttpRequest> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let head_str = String::from_utf8_lossy(&buf[..header_end]);
        let mut lines = head_str.split("\r\n");
        let first_line = lines.next()?;
        let mut parts = first_line.split_whitespace();
        let method = parts.next()?.to_string();
        let target = parts.next()?.to_string();

        let mut headers = HashMap::new();
        let mut content_length = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                let vv = v.trim().to_string();
                if kl == "content-length" {
                    content_length = vv.parse().unwrap_or(0);
                }
                headers.insert(kl, vv);
            }
        }

        while buf.len() < header_end + content_length {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        let body_end = (header_end + content_length).min(buf.len());
        let body = String::from_utf8_lossy(&buf[header_end..body_end]).into_owned();
        Some(RawHttpRequest {
            method,
            target,
            headers,
            body,
        })
    }

    async fn spawn_mock_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(RawHttpRequest) -> (u16, &'static str, Vec<(String, String)>, Vec<u8>)
            + Send
            + Sync
            + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    if let Some(req) = read_http_request(&mut sock).await {
                        let (status, reason, extra_headers, body) = handler(req);
                        let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
                        let mut has_ct = false;
                        for (k, v) in extra_headers {
                            if k.eq_ignore_ascii_case("content-type") {
                                has_ct = true;
                            }
                            head.push_str(&format!("{k}: {v}\r\n"));
                        }
                        if !has_ct {
                            head.push_str("Content-Type: application/json\r\n");
                        }
                        head.push_str(&format!(
                            "Content-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        ));
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(&body).await;
                    }
                });
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[tokio::test]
    async fn databricks_extracts_warehouse_id_handles_external_links_chunks_and_cancels_on_drop() {
        // 1. Separate presigned cloud storage chunk mock server: MUST NOT receive Databricks Bearer!
        type RecordedChunkRequests = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;
        let chunk_requests: RecordedChunkRequests = Arc::new(Mutex::new(Vec::new()));
        let chunk_requests_srv = chunk_requests.clone();

        let (chunk_base, chunk_srv) = spawn_mock_server(move |req| {
            chunk_requests_srv
                .lock()
                .unwrap()
                .push((req.target.clone(), req.headers.clone()));

            if req.target.starts_with("/chunk-0") {
                let body = serde_json::json!([
                    [
                        "7",
                        "32000",
                        "42",
                        "9000000000000",
                        "99999999999999999999999999",
                        "1.5",
                        "NaN",
                        "Infinity",
                        "-Infinity",
                        "true",
                        "AQID",
                        "[1,2,3]",
                        "{\"k\":\"v\"}",
                        "{\"a\":1}",
                        "{\"v\":true}",
                        "123.45",
                        "hello",
                        "2026-12-18",
                        "2026-12-18T01:02:03Z",
                        "2026-12-18T01:02:03",
                        "INTERVAL '1' DAY",
                        null
                    ]
                ])
                .to_string();
                (200, "OK", vec![], body.into_bytes())
            } else if req.target.starts_with("/chunk-1") {
                // Serve chunk-1 gzip-compressed to verify transparent gzip decoding!
                let body = serde_json::json!([
                    [
                        "8", "1", "2", "3", "4", "2.5", "3.5", "4.5", "5.5", "false",
                        "BAUG", "[]", "{}", "{}", "null", "0.01", "world",
                        "2026-12-19", "2026-12-19T00:00:00Z", "2026-12-19T00:00:00",
                        "INTERVAL '2' DAY", "present"
                    ]
                ])
                .to_string();
                let gz = gzip_stored_block(body.as_bytes());
                (
                    200,
                    "OK",
                    vec![("Content-Encoding".into(), "gzip".into())],
                    gz,
                )
            } else {
                (404, "Not Found", vec![], b"{}".to_vec())
            }
        })
        .await;

        // 2. Main Databricks API mock server
        let token_hits = Arc::new(AtomicUsize::new(0));
        let observed_warehouse_ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let poll_hits = Arc::new(AtomicUsize::new(0));
        let cancel_hits = Arc::new(Mutex::new(Vec::<String>::new()));
        let force_401_once = Arc::new(AtomicUsize::new(0));

        let token_hits_s = token_hits.clone();
        let wh_s = observed_warehouse_ids.clone();
        let poll_hits_s = poll_hits.clone();
        let cancel_hits_s = cancel_hits.clone();
        let force_401_s = force_401_once.clone();
        let chunk_base_s = chunk_base.clone();

        let (api_base, api_srv) = spawn_mock_server(move |req| {
            // OAuth M2M client_credentials endpoint
            if req.method == "POST" && req.target == "/oidc/v1/token" {
                let auth = req.headers.get("authorization").cloned().unwrap_or_default();
                assert!(
                    auth.starts_with("Basic "),
                    "M2M token exchange must send HTTP Basic auth, got {auth:?}"
                );
                assert!(
                    req.body.contains("grant_type=client_credentials")
                        && req.body.contains("scope=all-apis"),
                    "unexpected M2M form body: {}",
                    req.body
                );
                let n = token_hits_s.fetch_add(1, Ordering::SeqCst) + 1;
                let body = serde_json::json!({
                    "access_token": format!("m2m-tok-{n}"),
                    "token_type": "Bearer",
                    "expires_in": 3600
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }

            // Cancel endpoint
            if req.method == "POST" && req.target.ends_with("/cancel") {
                cancel_hits_s.lock().unwrap().push(req.target.clone());
                return (200, "OK", vec![], b"{}".to_vec());
            }

            // Statement execution POST
            if req.method == "POST" && req.target == "/api/2.0/sql/statements" {
                let auth = req.headers.get("authorization").cloned().unwrap_or_default();
                let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let wh = payload["warehouse_id"].as_str().unwrap_or("").to_string();
                wh_s.lock().unwrap().push(wh);
                let sql = payload["statement"].as_str().unwrap_or("");

                if sql == "SELECT 1" {
                    assert_eq!(auth, "Bearer m2m-tok-1");
                    let body = serde_json::json!({
                        "statement_id": "stmt-ping-1",
                        "status": { "state": "SUCCEEDED" },
                        "manifest": {
                            "format": "JSON_ARRAY",
                            "schema": { "column_count": 1, "columns": [{ "name": "1", "type_name": "INT", "type_text": "INT" }] },
                            "total_chunk_count": 1
                        },
                        "result": { "chunk_index": 0, "data_array": [["1"]] }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }

                if sql.contains("all_types_ext") {
                    if auth == "Bearer m2m-tok-1" && force_401_s.fetch_add(1, Ordering::SeqCst) == 0
                    {
                        return (
                            401,
                            "Unauthorized",
                            vec![],
                            r#"{"error_code":"INVALID_TOKEN","message":"token expired"}"#
                                .as_bytes()
                                .to_vec(),
                        );
                    }
                    assert_eq!(auth, "Bearer m2m-tok-2");
                    let body = serde_json::json!({
                        "statement_id": "stmt-ext-42",
                        "status": { "state": "PENDING" }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }

                if sql.contains("slow_drop_query") {
                    let body = serde_json::json!({
                        "statement_id": "stmt-cancel-drop-99",
                        "status": { "state": "RUNNING" }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }

                if sql.contains("slow_close_query") {
                    let body = serde_json::json!({
                        "statement_id": "stmt-cancel-close-77",
                        "status": { "state": "RUNNING" }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }
            }

            // Poll statement GET
            if req.method == "GET" && req.target == "/api/2.0/sql/statements/stmt-ext-42" {
                let p = poll_hits_s.fetch_add(1, Ordering::SeqCst);
                if p == 0 {
                    let body = serde_json::json!({
                        "statement_id": "stmt-ext-42",
                        "status": { "state": "RUNNING" }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }
                let body = serde_json::json!({
                    "statement_id": "stmt-ext-42",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": {
                        "format": "JSON_ARRAY",
                        "total_chunk_count": 2,
                        "schema": {
                            "column_count": 22,
                            "columns": [
                                { "name": "c_byte", "type_name": "BYTE", "type_text": "TINYINT" },
                                { "name": "c_short", "type_name": "SHORT", "type_text": "SMALLINT" },
                                { "name": "c_int", "type_name": "INT", "type_text": "INT" },
                                { "name": "c_long", "type_name": "LONG", "type_text": "BIGINT" },
                                { "name": "c_big_overflow", "type_name": "LONG", "type_text": "BIGINT" },
                                { "name": "c_float", "type_name": "FLOAT", "type_text": "FLOAT" },
                                { "name": "c_nan", "type_name": "DOUBLE", "type_text": "DOUBLE" },
                                { "name": "c_inf", "type_name": "DOUBLE", "type_text": "DOUBLE" },
                                { "name": "c_ninf", "type_name": "DOUBLE", "type_text": "DOUBLE" },
                                { "name": "c_bool", "type_name": "BOOLEAN", "type_text": "BOOLEAN" },
                                { "name": "c_bin", "type_name": "BINARY", "type_text": "BINARY" },
                                { "name": "c_arr", "type_name": "ARRAY", "type_text": "ARRAY<INT>" },
                                { "name": "c_map", "type_name": "MAP", "type_text": "MAP<STRING,STRING>" },
                                { "name": "c_struct", "type_name": "STRUCT", "type_text": "STRUCT<a:INT>" },
                                { "name": "c_var", "type_name": "VARIANT", "type_text": "VARIANT" },
                                { "name": "c_dec", "type_name": "DECIMAL", "type_text": "DECIMAL(10,2)" },
                                { "name": "c_str", "type_name": "STRING", "type_text": "STRING" },
                                { "name": "c_date", "type_name": "DATE", "type_text": "DATE" },
                                { "name": "c_ts", "type_name": "TIMESTAMP", "type_text": "TIMESTAMP" },
                                { "name": "c_tsntz", "type_name": "TIMESTAMP_NTZ", "type_text": "TIMESTAMP_NTZ" },
                                { "name": "c_iv", "type_name": "INTERVAL", "type_text": "INTERVAL DAY" },
                                { "name": "c_null", "type_name": "STRING", "type_text": "STRING" }
                            ]
                        }
                    },
                    "result": {
                        "chunk_index": 0,
                        "external_links": [{
                            "chunk_index": 0,
                            "external_link": format!("{chunk_base_s}/chunk-0?X-Amz-Signature=secret-sig"),
                            "next_chunk_index": 1,
                            "http_headers": {
                                "Authorization": "Bearer evil-header-must-strip",
                                "Cookie": "sid=must-strip",
                                "Host": "evil.host",
                                "x-amz-expected-bucket-owner": "123456789012"
                            }
                        }]
                    }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }

            if req.method == "GET"
                && req.target == "/api/2.0/sql/statements/stmt-ext-42/result/chunks/1"
            {
                let body = serde_json::json!({
                    "chunk_index": 1,
                    "external_links": [{
                        "chunk_index": 1,
                        "external_link": format!("{chunk_base_s}/chunk-1?X-Amz-Signature=secret-sig-2")
                    }]
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }

            if req.method == "GET"
                && (req.target == "/api/2.0/sql/statements/stmt-cancel-drop-99"
                    || req.target == "/api/2.0/sql/statements/stmt-cancel-close-77")
            {
                let id = req.target.rsplit('/').next().unwrap();
                let body = serde_json::json!({
                    "statement_id": id,
                    "status": { "state": "RUNNING" }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }

            (404, "Not Found", vec![], b"{}".to_vec())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::OAuthM2m);
        let secrets = ResolvedSecrets {
            client_secret: Some("super-secret-m2m-value".into()),
            ..Default::default()
        };

        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        // Capabilities check
        let caps = driver.capabilities();
        assert_eq!(caps.data_model, DataModel::Tabular);
        assert!(caps.supports_schemas);
        assert!(caps.supports_cancel);
        assert!(caps.supports_explain);
        assert!(caps.supports_pagination);
        assert!(!caps.supports_transactions);
        assert!(!caps.supports_inline_edit);

        // Execute multi-chunk EXTERNAL_LINKS query with PENDING -> RUNNING -> SUCCEEDED + 401 retry
        let res = driver
            .execute_read("main", "SELECT * FROM all_types_ext", None)
            .await
            .unwrap();

        assert_eq!(
            token_hits.load(Ordering::SeqCst),
            2,
            "initial M2M token + 401 refresh"
        );
        assert!(
            observed_warehouse_ids
                .lock()
                .unwrap()
                .iter()
                .all(|w| w == "abc123"),
            "all requests must use extracted warehouse_id abc123"
        );
        assert_eq!(res.rows.len(), 2);
        assert_eq!(res.columns.len(), 22);
        // Verify chunk-1 (gzip-compressed) decoded properly
        assert_eq!(res.rows[1][0], Value::Int(8));
        assert_eq!(res.rows[1][10], Value::Bytes(vec![4, 5, 6]));
        assert_eq!(res.rows[1][16], Value::Text("world".into()));

        // Verify NO Authorization or Cookie leaked to presigned chunk server; safe header preserved
        {
            let reqs = chunk_requests.lock().unwrap();
            assert_eq!(reqs.len(), 2);
            for (target, hdrs) in reqs.iter() {
                assert_eq!(
                    hdrs.get("authorization"),
                    None,
                    "Databricks Authorization must never leak to presigned chunk {target}"
                );
                assert_eq!(
                    hdrs.get("cookie"),
                    None,
                    "Cookie header must be stripped on presigned chunk {target}"
                );
                assert_ne!(
                    hdrs.get("host").map(String::as_str),
                    Some("evil.host"),
                    "Host override must be stripped on presigned chunk {target}"
                );
            }
            assert_eq!(
                reqs[0].1.get("x-amz-expected-bucket-owner").map(String::as_str),
                Some("123456789012")
            );
        }

        // Verify typed value decoding across all Databricks types
        let row0 = &res.rows[0];
        assert_eq!(row0[0], Value::Int(7));
        assert_eq!(row0[1], Value::Int(32000));
        assert_eq!(row0[2], Value::Int(42));
        assert_eq!(row0[3], Value::Int(9_000_000_000_000));
        assert_eq!(row0[4], Value::Text("99999999999999999999999999".into()));
        assert_eq!(row0[5], Value::Float(1.5));
        assert!(matches!(row0[6], Value::Float(f) if f.is_nan()));
        assert!(matches!(row0[7], Value::Float(f) if f.is_infinite() && f.is_sign_positive()));
        assert!(matches!(row0[8], Value::Float(f) if f.is_infinite() && f.is_sign_negative()));
        assert_eq!(row0[9], Value::Bool(true));
        assert_eq!(row0[10], Value::Bytes(vec![1, 2, 3]));
        assert_eq!(row0[11], Value::Json(serde_json::json!([1, 2, 3])));
        assert_eq!(row0[12], Value::Json(serde_json::json!({"k": "v"})));
        assert_eq!(row0[13], Value::Json(serde_json::json!({"a": 1})));
        assert_eq!(row0[14], Value::Json(serde_json::json!({"v": true})));
        assert_eq!(row0[15], Value::Text("123.45".into()));
        assert_eq!(row0[16], Value::Text("hello".into()));
        assert_eq!(row0[17], Value::Text("2026-12-18".into()));
        assert_eq!(row0[18], Value::Text("2026-12-18T01:02:03Z".into()));
        assert_eq!(row0[19], Value::Text("2026-12-18T01:02:03".into()));
        assert_eq!(row0[20], Value::Text("INTERVAL '1' DAY".into()));
        assert_eq!(row0[21], Value::Null);

        // Cancel on drop
        let driver = Arc::new(driver);
        {
            let d = driver.clone();
            let slow_fut = tokio::spawn(async move {
                let _ = d
                    .execute_read("main", "SELECT * FROM slow_drop_query", None)
                    .await;
            });
            tokio::time::sleep(Duration::from_millis(180)).await;
            slow_fut.abort();
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            cancel_hits
                .lock()
                .unwrap()
                .iter()
                .any(|p| p == "/api/2.0/sql/statements/stmt-cancel-drop-99/cancel"),
            "dropping in-flight future must fire POST /cancel, saw {:?}",
            *cancel_hits.lock().unwrap()
        );
        assert_eq!(driver.cancels_fired(), 1);

        // Cancel on close() while a query is in flight — must fire at most once even after task abort
        let d_close = driver.clone();
        let in_flight = tokio::spawn(async move {
            let _ = d_close
                .execute_read("main", "SELECT * FROM slow_close_query", None)
                .await;
        });
        tokio::time::sleep(Duration::from_millis(180)).await;
        driver.close().await.unwrap();
        in_flight.abort();
        tokio::time::sleep(Duration::from_millis(120)).await;

        let close_cancels = cancel_hits
            .lock()
            .unwrap()
            .iter()
            .filter(|p| *p == "/api/2.0/sql/statements/stmt-cancel-close-77/cancel")
            .count();
        assert_eq!(
            close_cancels, 1,
            "close() + abort must fire cancel at most once"
        );
        assert_eq!(driver.cancels_fired(), 2);

        // Debug redaction check
        let dbg = format!("{driver:?}");
        assert!(!dbg.contains("super-secret-m2m-value"));
        assert!(!dbg.contains("m2m-tok-"));

        api_srv.abort();
        chunk_srv.abort();
    }

    #[tokio::test]
    async fn databricks_pat_auth_inline_multi_chunk_fetch_page_and_stream_read() {
        let (api_base, api_srv) = spawn_mock_server(move |req| {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("Bearer dapi-secret-pat-123")
            );
            if req.method == "POST" && req.target == "/api/2.0/sql/statements" {
                let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let sql = payload["statement"].as_str().unwrap_or("");
                if sql == "SELECT 1" {
                    let body = serde_json::json!({
                        "statement_id": "stmt-pat-ping",
                        "status": { "state": "SUCCEEDED" },
                        "manifest": {
                            "schema": { "columns": [{ "name": "1", "type_name": "INT" }] },
                            "total_chunk_count": 1
                        },
                        "result": { "chunk_index": 0, "data_array": [["1"]] }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }
                if sql.contains("SELECT COUNT(*)") {
                    let body = serde_json::json!({
                        "statement_id": "stmt-cnt",
                        "status": { "state": "SUCCEEDED" },
                        "manifest": {
                            "schema": { "columns": [{ "name": "cnt", "type_name": "LONG" }] },
                            "total_chunk_count": 1
                        },
                        "result": { "chunk_index": 0, "data_array": [["42"]] }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }
                let body = serde_json::json!({
                    "statement_id": "stmt-inline-multi",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": {
                        "total_chunk_count": 2,
                        "schema": {
                            "columns": [
                                { "name": "id", "type_name": "INT" },
                                { "name": "name", "type_name": "STRING" }
                            ]
                        }
                    },
                    "result": {
                        "chunk_index": 0,
                        "next_chunk_index": 1,
                        "data_array": [["1", "alice"], ["2", "bob"]]
                    }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if req.method == "GET"
                && req.target == "/api/2.0/sql/statements/stmt-inline-multi/result/chunks/1"
            {
                let body = serde_json::json!({
                    "chunk_index": 1,
                    "data_array": [["3", "carol"]]
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            (404, "Not Found", vec![], b"{}".to_vec())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::Pat);
        let secrets = ResolvedSecrets {
            access_token: Some("dapi-secret-pat-123".into()),
            ..Default::default()
        };
        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        let dbg = format!("{driver:?}");
        assert!(!dbg.contains("dapi-secret-pat-123"));

        let res = driver
            .execute_read("main", "SELECT id, name FROM users", None)
            .await
            .unwrap();
        assert_eq!(res.rows.len(), 3);
        assert_eq!(
            res.rows[2],
            vec![Value::Int(3), Value::Text("carol".into())]
        );

        let lim_res = driver
            .execute_read("main", "SELECT id, name FROM users", Some(2))
            .await
            .unwrap();
        assert_eq!(lim_res.rows.len(), 2);
        assert!(lim_res.truncated);

        let page = driver
            .fetch_page(
                "main",
                PageRequest {
                    object: "analytics.users".into(),
                    limit: 10,
                    offset: 0,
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
        assert_eq!(page.rows.len(), 3);
        assert_eq!(page.total_count, Some(42));

        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let sent = driver
            .stream_read(
                "main",
                ReadSource::Object {
                    object: "analytics.users".into(),
                    filter: None,
                    sort: vec![],
                },
                2,
                tx,
            )
            .await
            .unwrap();
        assert_eq!(sent, 3);
        let mut received_rows = Vec::new();
        while let Some(batch) = rx.recv().await {
            if let ReadBatch::Rows(r) = batch {
                received_rows.extend(r);
            }
        }
        assert_eq!(received_rows.len(), 3);

        driver.close().await.unwrap();
        api_srv.abort();
    }

    #[tokio::test]
    async fn databricks_oauth_u2m_pkce_discovery_refresh_and_token_persist() {
        let persisted: Arc<Mutex<Vec<OAuthTokenSet>>> = Arc::new(Mutex::new(Vec::new()));
        let persisted_cb = persisted.clone();
        let persist_fn: TokenPersistFn = Arc::new(move |set| {
            persisted_cb.lock().unwrap().push(set);
            Ok(())
        });

        let api_base_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let api_base_srv = api_base_holder.clone();

        let (api_base, api_srv) = spawn_mock_server(move |req| {
            if req.method == "GET" && req.target == "/oidc/.well-known/oauth-authorization-server" {
                let base = api_base_srv.lock().unwrap().clone();
                let body = serde_json::json!({
                    "authorization_endpoint": format!("{base}/oidc/custom/authorize"),
                    "token_endpoint": format!("{base}/oidc/custom/token")
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if req.method == "POST" && req.target == "/oidc/custom/token" {
                assert!(req.body.contains("grant_type=refresh_token"));
                assert!(req.body.contains("refresh_token=old-refresh-tok"));
                assert!(req.body.contains("client_id=custom-u2m-client"));
                let body = serde_json::json!({
                    "access_token": "u2m-fresh-access",
                    "refresh_token": "u2m-rotated-refresh",
                    "expires_in": 3600
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if req.method == "POST" && req.target == "/api/2.0/sql/statements" {
                assert_eq!(
                    req.headers.get("authorization").map(String::as_str),
                    Some("Bearer u2m-fresh-access")
                );
                let body = serde_json::json!({
                    "statement_id": "stmt-u2m-1",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": {
                        "schema": { "columns": [{ "name": "1", "type_name": "INT" }] },
                        "total_chunk_count": 1
                    },
                    "result": { "chunk_index": 0, "data_array": [["1"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            (404, "Not Found", vec![], b"{}".to_vec())
        })
        .await;
        *api_base_holder.lock().unwrap() = api_base.clone();

        let cfg = databricks_cfg(DatabricksAuthMode::OAuthU2mPkce);
        let expired = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            - 10;
        let secrets = ResolvedSecrets {
            oauth_access_token: Some("expired-u2m-access".into()),
            oauth_refresh_token: Some("old-refresh-tok".into()),
            oauth_expires_at: Some(expired),
            ..Default::default()
        };

        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            Some(persist_fn),
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        {
            let saved = persisted.lock().unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].access_token, "u2m-fresh-access");
            assert_eq!(saved[0].refresh_token.as_deref(), Some("u2m-rotated-refresh"));
        }

        let dbg = format!("{driver:?}");
        assert!(!dbg.contains("u2m-fresh-access"));
        assert!(!dbg.contains("u2m-rotated-refresh"));

        driver.close().await.unwrap();
        api_srv.abort();
    }

    #[tokio::test]
    async fn databricks_external_links_ssrf_redirect_and_error_redaction() {
        let prod_base = "https://adb-1234567890.12.azuredatabricks.net";

        for ok_url in [
            "https://databricks-results.s3.us-west-2.amazonaws.com/chunk?X-Amz-Signature=abc",
            "https://databricks-results.s3.cn-north-1.amazonaws.com.cn/chunk",
            "https://myacct.blob.core.windows.net/results/chunk?sig=abc",
            "https://myacct.blob.core.chinacloudapi.cn/results/chunk",
            "https://myacct.blob.core.usgovcloudapi.net/results/chunk",
            "https://myacct.dfs.core.windows.net/results/chunk",
            "https://storage.googleapis.com/bucket/chunk",
            "https://bucket.storage.googleapis.com/chunk",
            "https://adb-1234567890.12.azuredatabricks.net/same-origin/chunk",
        ] {
            assert!(
                validate_external_link_url(ok_url, prod_base).is_ok(),
                "expected allowed URL: {ok_url}"
            );
        }

        for bad_url in [
            "http://169.254.169.254/latest/meta-data/",
            "https://169.254.169.254/latest/meta-data/",
            "https://127.0.0.1/internal",
            "https://localhost/internal",
            "https://evil.example.com/chunk",
            "http://databricks-results.s3.amazonaws.com/chunk",
            "https://user:pass@databricks-results.s3.amazonaws.com/chunk",
            "https://databricks-results.s3.amazonaws.com/chunk#frag",
            "file:///etc/passwd",
        ] {
            assert!(
                validate_external_link_url(bad_url, prod_base).is_err(),
                "expected rejected URL: {bad_url}"
            );
        }

        let (redir_base, redir_srv) = spawn_mock_server(move |_req| {
            (
                302,
                "Found",
                vec![("Location".into(), "http://169.254.169.254/latest".into())],
                Vec::new(),
            )
        })
        .await;
        let redir_base_s = redir_base.clone();

        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let (api_base, api_srv) = spawn_mock_server(move |req| {
            let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
            let sql = payload["statement"].as_str().unwrap_or("");
            if sql == "SELECT 1" {
                let body = serde_json::json!({
                    "statement_id": "stmt-ssrf-ping",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "1", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["1"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("redir_test") {
                let body = serde_json::json!({
                    "statement_id": "stmt-redir",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "x", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": {
                        "external_links": [{
                            "chunk_index": 0,
                            "external_link": format!("{redir_base_s}/chunk?X-Amz-Signature=never-leak")
                        }]
                    }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("conn_err_test") {
                let body = serde_json::json!({
                    "statement_id": "stmt-conn-err",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "x", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": {
                        "external_links": [{
                            "chunk_index": 0,
                            "external_link": format!("http://127.0.0.1:{closed_port}/chunk?X-Amz-Signature=TOP_SECRET_PRESIGNED_SIG")
                        }]
                    }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            (404, "Not Found", vec![], b"{}".to_vec())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::Pat);
        let secrets = ResolvedSecrets {
            access_token: Some("pat-ssrf".into()),
            ..Default::default()
        };
        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        let redir_err = driver
            .execute_read("main", "SELECT * FROM redir_test", None)
            .await
            .unwrap_err();
        assert!(redir_err.to_string().contains("302"), "got: {redir_err}");

        let conn_err = driver
            .execute_read("main", "SELECT * FROM conn_err_test", None)
            .await
            .unwrap_err();
        assert!(
            !conn_err.to_string().contains("TOP_SECRET_PRESIGNED_SIG"),
            "presigned signature leaked in error: {conn_err}"
        );

        driver.close().await.unwrap();
        api_srv.abort();
        redir_srv.abort();
    }

    #[tokio::test]
    async fn databricks_unity_catalog_introspection_and_hive_metastore_fallback() {
        let (uc_base, uc_srv) = spawn_mock_server(move |req| {
            let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
            let sql = payload["statement"].as_str().unwrap_or("");
            if sql == "SELECT 1" {
                let body = serde_json::json!({
                    "statement_id": "s1",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "1", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["1"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.eq_ignore_ascii_case("SHOW CATALOGS") {
                let body = serde_json::json!({
                    "statement_id": "s2",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "catalog", "type_name": "STRING" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["main"], ["analytics"], ["system"], ["__databricks_internal"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("information_schema`.`tables`") {
                let body = serde_json::json!({
                    "statement_id": "s3",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [
                        { "name": "table_schema", "type_name": "STRING" },
                        { "name": "table_name", "type_name": "STRING" },
                        { "name": "table_type", "type_name": "STRING" }
                    ] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [
                        ["default", "orders", "MANAGED"],
                        ["default", "active_orders", "VIEW"]
                    ] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("information_schema`.`columns`") {
                let body = serde_json::json!({
                    "statement_id": "s4",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [
                        { "name": "table_schema", "type_name": "STRING" },
                        { "name": "table_name", "type_name": "STRING" },
                        { "name": "column_name", "type_name": "STRING" },
                        { "name": "data_type", "type_name": "STRING" },
                        { "name": "is_nullable", "type_name": "STRING" },
                        { "name": "column_default", "type_name": "STRING" }
                    ] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [
                        ["default", "orders", "id", "BIGINT", "NO", null],
                        ["default", "active_orders", "id", "BIGINT", "YES", null]
                    ] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("information_schema`.`views`") {
                let body = serde_json::json!({
                    "statement_id": "s5",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [
                        { "name": "view_definition", "type_name": "STRING" }
                    ] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["SELECT id FROM orders WHERE active = true"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            (404, "Not Found", vec![], b"{}".to_vec())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::Pat);
        let secrets = ResolvedSecrets {
            access_token: Some("pat-uc".into()),
            ..Default::default()
        };
        let uc_driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&uc_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        let catalogs = uc_driver.list_databases().await.unwrap();
        assert_eq!(catalogs, vec!["main", "analytics"]);

        let schema = uc_driver.get_schema("main", None).await.unwrap();
        assert_eq!(schema.database, "main");
        assert_eq!(schema.objects.len(), 2);
        assert_eq!(schema.objects[0].name, "orders");
        assert_eq!(schema.objects[0].kind, "table");
        assert_eq!(schema.objects[0].schema.as_deref(), Some("default"));
        assert_eq!(schema.objects[0].columns.len(), 1);
        assert!(!schema.objects[0].columns[0].nullable);
        assert_eq!(schema.objects[1].name, "active_orders");
        assert_eq!(schema.objects[1].kind, "view");

        let vdef = uc_driver
            .view_definition("main", Some("default"), "active_orders")
            .await
            .unwrap();
        assert_eq!(
            vdef.as_deref(),
            Some("SELECT id FROM orders WHERE active = true")
        );

        uc_driver.close().await.unwrap();
        uc_srv.abort();

        // Part B: hive_metastore fallback (Unity Catalog disabled)
        let (hm_base, hm_srv) = spawn_mock_server(move |req| {
            let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
            let sql = payload["statement"].as_str().unwrap_or("");
            if sql == "SELECT 1" {
                let body = serde_json::json!({
                    "statement_id": "h1",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "1", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["1"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.eq_ignore_ascii_case("SHOW CATALOGS") || sql.contains("information_schema") {
                let body = serde_json::json!({
                    "statement_id": "h-err",
                    "status": {
                        "state": "FAILED",
                        "error": { "error_code": "INVALID_STATE", "message": "Unity Catalog is not enabled" }
                    }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.starts_with("SHOW SCHEMAS IN") {
                let body = serde_json::json!({
                    "statement_id": "h2",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "databaseName", "type_name": "STRING" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["default"], ["information_schema"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.starts_with("SHOW TABLES IN") {
                let body = serde_json::json!({
                    "statement_id": "h3",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [
                        { "name": "database", "type_name": "STRING" },
                        { "name": "tableName", "type_name": "STRING" },
                        { "name": "isTemporary", "type_name": "BOOLEAN" }
                    ] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["default", "events", "false"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.starts_with("DESCRIBE ") {
                assert!(
                    !sql.starts_with("DESCRIBE TABLE"),
                    "must use `DESCRIBE ...` (not DESCRIBE TABLE) to satisfy QueryClassifier"
                );
                let body = serde_json::json!({
                    "statement_id": "h4",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [
                        { "name": "col_name", "type_name": "STRING" },
                        { "name": "data_type", "type_name": "STRING" },
                        { "name": "comment", "type_name": "STRING" }
                    ] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [
                        ["event_id", "bigint", null],
                        ["payload", "string", "raw"],
                        ["# Partition Information", "", ""],
                        ["# col_name", "data_type", "comment"],
                        ["dt", "date", null]
                    ] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            (404, "Not Found", vec![], b"{}".to_vec())
        })
        .await;

        let hm_driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&hm_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        assert_eq!(
            hm_driver.list_databases().await.unwrap(),
            vec!["hive_metastore"]
        );
        let hm_schema = hm_driver.get_schema("hive_metastore", None).await.unwrap();
        assert_eq!(hm_schema.objects.len(), 1);
        assert_eq!(hm_schema.objects[0].name, "events");
        assert_eq!(hm_schema.objects[0].schema.as_deref(), Some("default"));
        assert_eq!(hm_schema.objects[0].columns.len(), 2);
        assert_eq!(hm_schema.objects[0].columns[0].name, "event_id");
        assert_eq!(hm_schema.objects[0].columns[1].name, "payload");
        hm_driver.close().await.unwrap();
        hm_srv.abort();
    }

    #[tokio::test]
    async fn databricks_layer2_classifier_blocks_writes_before_http_post() {
        let post_count = Arc::new(AtomicUsize::new(0));
        let post_count_s = post_count.clone();

        let (api_base, api_srv) = spawn_mock_server(move |req| {
            let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
            let sql = payload["statement"].as_str().unwrap_or("");
            if sql == "SELECT 1" {
                let body = serde_json::json!({
                    "statement_id": "s-ping",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "1", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["1"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            post_count_s.fetch_add(1, Ordering::SeqCst);
            (500, "Internal Server Error", vec![], b"{}".to_vec())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::Pat);
        let secrets = ResolvedSecrets {
            access_token: Some("pat-guard".into()),
            ..Default::default()
        };
        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        for blocked_sql in [
            "COPY INTO target FROM '/tmp/data'",
            "OPTIMIZE main.default.events",
            "VACUUM main.default.events RETAIN 0 HOURS",
            "RESTORE TABLE main.default.events TO VERSION AS OF 1",
            "FSCK REPAIR TABLE main.default.events",
            "CALL my_proc()",
            "INSERT INTO t VALUES (1)",
            "SELECT 1; DROP TABLE t",
        ] {
            let err = driver
                .execute_read("main", blocked_sql, None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, MantaError::QueryRejected(_)),
                "expected QueryRejected for `{blocked_sql}`, got {err:?}"
            );
        }

        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let err_stream = driver
            .stream_read("main", ReadSource::Query("VACUUM t".into()), 10, tx)
            .await
            .unwrap_err();
        assert!(matches!(err_stream, MantaError::QueryRejected(_)));

        let err_page = driver
            .fetch_page(
                "main",
                PageRequest {
                    object: "events".into(),
                    limit: 10,
                    offset: 0,
                    sort: vec![],
                    filter: Some("1=1); DROP TABLE events; --".into()),
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err_page, MantaError::QueryRejected(_)));

        assert_eq!(
            post_count.load(Ordering::SeqCst),
            0,
            "blocked queries must never reach HTTP POST"
        );

        driver.close().await.unwrap();
        api_srv.abort();
    }

    #[tokio::test]
    async fn databricks_writes_import_script_and_unsupported_inline_edits() {
        let seen_writes = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_writes_s = seen_writes.clone();

        let (api_base, api_srv) = spawn_mock_server(move |req| {
            let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
            let sql = payload["statement"].as_str().unwrap_or("").to_string();
            if sql != "SELECT 1" {
                seen_writes_s.lock().unwrap().push(sql.clone());
            }
            let body = serde_json::json!({
                "statement_id": "s-w",
                "status": { "state": "SUCCEEDED" },
                "manifest": { "schema": { "columns": [{ "name": "num_affected_rows", "type_name": "LONG" }] }, "total_chunk_count": 1 },
                "result": { "chunk_index": 0, "data_array": [["2"]] }
            })
            .to_string();
            (200, "OK", vec![], body.into_bytes())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::Pat);
        let secrets = ResolvedSecrets {
            access_token: Some("pat-write".into()),
            ..Default::default()
        };
        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        assert!(matches!(
            driver.apply_edits("main", "t", &[]).await,
            Err(MantaError::Unsupported(_))
        ));
        assert!(matches!(
            driver.apply_mutations("main", "t", &[]).await,
            Err(MantaError::Unsupported(_))
        ));

        let wr = driver
            .execute_write("main", "INSERT INTO t VALUES (1), (2)")
            .await
            .unwrap();
        assert_eq!(wr.rows_affected, 2);

        assert!(matches!(
            driver
                .execute_script("main", &["INSERT INTO t VALUES (1)".into()], true, None)
                .await,
            Err(MantaError::Unsupported(_))
        ));
        let script = driver
            .execute_script("main", &["INSERT INTO t VALUES (3)".into()], false, None)
            .await
            .unwrap();
        assert_eq!(script.statements_executed, 1);

        // execute_script preserves Cancelled and Auth errors instead of flattening to Driver.
        let (err_base, err_srv) = spawn_mock_server(move |req| {
            let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
            let sql = payload["statement"].as_str().unwrap_or("");
            if sql == "SELECT 1" {
                let body = serde_json::json!({
                    "statement_id": "s-ok",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "1", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["1"]] }
                })
                .to_string();
                (200, "OK", vec![], body.into_bytes())
            } else if sql.contains("CANCEL_ME") {
                let body = serde_json::json!({
                    "statement_id": "s-cancel",
                    "status": { "state": "CANCELED" }
                })
                .to_string();
                (200, "OK", vec![], body.into_bytes())
            } else {
                (401, "Unauthorized", vec![], b"{\"message\":\"bad token\"}".to_vec())
            }
        })
        .await;
        let err_driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&err_base),
                token_url: None,
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            err_driver
                .execute_script("main", &["SELECT 'CANCEL_ME'".into()], false, None)
                .await,
            Err(MantaError::Cancelled)
        ));
        assert!(matches!(
            err_driver
                .execute_script("main", &["SELECT 'AUTH_ME'".into()], false, None)
                .await,
            Err(MantaError::Auth(_))
        ));
        err_driver.close().await.unwrap();
        err_srv.abort();

        let (tx_bad, rx_bad) = tokio::sync::mpsc::channel(2);
        let (ptx_bad, _prx_bad) = tokio::sync::mpsc::channel(2);
        drop(tx_bad);
        assert!(matches!(
            driver
                .import_rows(
                    "main",
                    RowImportPlan {
                        target_table: "events".into(),
                        columns: vec!["id".into()],
                        create_table_sql: None,
                        single_transaction: true,
                        on_error: RowErrorPolicy::StopKeep,
                    },
                    rx_bad,
                    ptx_bad,
                )
                .await,
            Err(MantaError::Unsupported(_))
        ));

        let (tx_rb, rx_rb) = tokio::sync::mpsc::channel(2);
        let (ptx_rb, _prx_rb) = tokio::sync::mpsc::channel(2);
        drop(tx_rb);
        assert!(matches!(
            driver
                .import_rows(
                    "main",
                    RowImportPlan {
                        target_table: "events".into(),
                        columns: vec!["id".into()],
                        create_table_sql: None,
                        single_transaction: false,
                        on_error: RowErrorPolicy::Rollback,
                    },
                    rx_rb,
                    ptx_rb,
                )
                .await,
            Err(MantaError::Unsupported(_))
        ));

        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (ptx, mut prx) = tokio::sync::mpsc::channel(4);
        tx.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Int(10), Value::Text("ok".into())],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(20), Value::Null],
            },
        ]))
        .await
        .unwrap();
        tx.send(ImportBatchMsg::Finish).await.unwrap();
        let outcome = driver
            .import_rows(
                "main",
                RowImportPlan {
                    target_table: "default.events".into(),
                    columns: vec!["id".into(), "label".into()],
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
        assert!(prx.recv().await.is_some());

        let (stx_bad, srx_bad) = tokio::sync::mpsc::channel(2);
        let (sptx_bad, _sprx_bad) = tokio::sync::mpsc::channel(2);
        drop(stx_bad);
        assert!(matches!(
            driver
                .import_sql("main", true, false, srx_bad, sptx_bad)
                .await,
            Err(MantaError::Unsupported(_))
        ));

        let (stx, srx) = tokio::sync::mpsc::channel(4);
        let (sptx, _sprx) = tokio::sync::mpsc::channel(4);
        stx.send(SqlStreamMsg::Statement(SqlChunk {
            index: 0,
            line: 1,
            sql: "DELETE FROM events WHERE id = 10".into(),
        }))
        .await
        .unwrap();
        stx.send(SqlStreamMsg::Finish).await.unwrap();
        let sql_out = driver
            .import_sql("main", false, false, srx, sptx)
            .await
            .unwrap();
        assert_eq!(sql_out.executed, 1);

        driver.close().await.unwrap();
        api_srv.abort();
    }

    #[test]
    fn databricks_host_warehouse_statement_validation_and_registry() {
        assert_eq!(
            normalize_workspace_host("https://adb-123.12.azuredatabricks.net/").unwrap(),
            ("adb-123.12.azuredatabricks.net".to_string(), None)
        );
        assert_eq!(
            normalize_workspace_host("dbc-abc.cloud.databricks.com:8443").unwrap(),
            ("dbc-abc.cloud.databricks.com".to_string(), Some(8443))
        );
        for bad_host in [
            "",
            "   ",
            "http://adb-123.azuredatabricks.net",
            "ftp://adb-123.azuredatabricks.net",
            "user@adb-123.azuredatabricks.net",
            "adb-123.azuredatabricks.net/extra/path",
            "adb-123.azuredatabricks.net?q=1",
            "adb-123.azuredatabricks.net#frag",
            "adb-123.azuredatabricks.net\r\nX-Evil: 1",
        ] {
            assert!(
                normalize_workspace_host(bad_host).is_err(),
                "expected invalid workspace_host: {bad_host:?}"
            );
        }

        assert_eq!(
            extract_warehouse_id("/sql/1.0/warehouses/abc123_XYZ-9").unwrap(),
            "abc123_XYZ-9"
        );
        assert_eq!(
            extract_warehouse_id("/sql/1.0/warehouses/abc123/").unwrap(),
            "abc123"
        );
        assert_eq!(
            extract_warehouse_id("/sql/1.0/endpoints/ep_42").unwrap(),
            "ep_42"
        );
        assert_eq!(extract_warehouse_id("raw_wh_1").unwrap(), "raw_wh_1");

        for bad in [
            "",
            "   ",
            "/sql/1.0/warehouses/",
            "/sql/1.0/warehouses/abc/extra",
            "/sql/1.0/warehouses/../evil",
            "/sql/1.0/warehouses/abc?x=1",
            "/sql/protocolv1/o/123/456",
            "bad id with space",
        ] {
            assert!(
                extract_warehouse_id(bad).is_err(),
                "expected invalid http_path: {bad:?}"
            );
        }

        assert!(validate_statement_id("01ef-2345_abcd").is_ok());
        for bad_id in ["", " 123", "../cancel", "id?x=1", "a/b"] {
            assert!(
                validate_statement_id(bad_id).is_err(),
                "expected invalid statement_id: {bad_id:?}"
            );
        }

        assert!(validate_token_header_value("PAT", "dapi-ok").is_ok());
        assert!(validate_token_header_value("PAT", "bad\r\ntoken").is_err());

        let mut reg = DriverRegistry::new();
        crate::register_builtin_drivers(&mut reg, test_ssh());
        assert!(reg.supports(EngineKind::Databricks));
    }

    #[tokio::test]
    async fn databricks_inline_size_limit_retries_external_links_and_terminal_states() {
        let (chunk_base, chunk_srv) = spawn_mock_server(move |_req| {
            let body = serde_json::json!([["100", "from_external"]]).to_string();
            (200, "OK", vec![], body.into_bytes())
        })
        .await;
        let chunk_base_s = chunk_base.clone();
        let seen_dispositions: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_disp_s = seen_dispositions.clone();
        let cancel_hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let cancel_hits_s = cancel_hits.clone();

        let (api_base, api_srv) = spawn_mock_server(move |req| {
            if req.method == "POST" && req.target.ends_with("/cancel") {
                cancel_hits_s.lock().unwrap().push(req.target.clone());
                return (200, "OK", vec![], b"{}".to_vec());
            }
            let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
            let sql = payload["statement"].as_str().unwrap_or("");
            let disp = payload["disposition"].as_str().unwrap_or("").to_string();

            if sql == "SELECT 1" {
                let body = serde_json::json!({
                    "statement_id": "s-p",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "1", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["1"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("huge_result") {
                seen_disp_s.lock().unwrap().push(disp.clone());
                if disp == "INLINE" {
                    let body = serde_json::json!({
                        "error_code": "INVALID_PARAMETER_VALUE",
                        "message": "INLINE_RESULTS_TOO_LARGE: inline result exceeds size limit, use EXTERNAL_LINKS"
                    })
                    .to_string();
                    return (400, "Bad Request", vec![], body.into_bytes());
                }
                let body = serde_json::json!({
                    "statement_id": "s-huge",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": {
                        "total_chunk_count": 1,
                        "schema": { "columns": [
                            { "name": "id", "type_name": "INT" },
                            { "name": "src", "type_name": "STRING" }
                        ] }
                    },
                    "result": {
                        "external_links": [{
                            "chunk_index": 0,
                            "external_link": format!("{chunk_base_s}/big-chunk")
                        }]
                    }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("canceled_stmt") {
                let body = serde_json::json!({
                    "statement_id": "s-can",
                    "status": { "state": "CANCELED" }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("closed_stmt") {
                let body = serde_json::json!({
                    "statement_id": "s-cls",
                    "status": { "state": "CLOSED" }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("denied_stmt") {
                let body = serde_json::json!({
                    "statement_id": "s-den",
                    "status": {
                        "state": "FAILED",
                        "error": { "error_code": "PERMISSION_DENIED", "message": "not allowed" }
                    }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if sql.contains("stream_drop_cancel") {
                let body = serde_json::json!({
                    "statement_id": "s-stream-drop",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": {
                        "total_chunk_count": 2,
                        "schema": { "columns": [{ "name": "n", "type_name": "INT" }] }
                    },
                    "result": {
                        "chunk_index": 0,
                        "next_chunk_index": 1,
                        "data_array": [["1"], ["2"]]
                    }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            (404, "Not Found", vec![], b"{}".to_vec())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::Pat);
        let secrets = ResolvedSecrets {
            access_token: Some("pat-edge".into()),
            ..Default::default()
        };
        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        // Auto-retry INLINE -> EXTERNAL_LINKS
        let res = driver
            .execute_read("main", "SELECT * FROM huge_result", None)
            .await
            .unwrap();
        assert_eq!(
            *seen_dispositions.lock().unwrap(),
            vec!["INLINE", "EXTERNAL_LINKS"]
        );
        assert_eq!(
            res.rows,
            vec![vec![Value::Int(100), Value::Text("from_external".into())]]
        );

        // Terminal states
        assert!(matches!(
            driver
                .execute_read("main", "SELECT * FROM canceled_stmt", None)
                .await,
            Err(MantaError::Cancelled)
        ));
        assert!(matches!(
            driver
                .execute_read("main", "SELECT * FROM closed_stmt", None)
                .await,
            Err(MantaError::Driver(_))
        ));
        assert!(matches!(
            driver
                .execute_read("main", "SELECT * FROM denied_stmt", None)
                .await,
            Err(MantaError::Auth(_))
        ));

        // Dropping stream_read receiver triggers server-side cancel
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(rx);
        let sent = driver
            .stream_read(
                "main",
                ReadSource::Query("SELECT * FROM stream_drop_cancel".into()),
                1,
                tx,
            )
            .await
            .unwrap();
        assert_eq!(sent, 0);
        assert!(
            cancel_hits
                .lock()
                .unwrap()
                .iter()
                .any(|p| p == "/api/2.0/sql/statements/s-stream-drop/cancel")
        );

        driver.close().await.unwrap();
        api_srv.abort();
        chunk_srv.abort();
    }

    #[tokio::test]
    async fn databricks_oauth_u2m_discovery_404_falls_back_to_oidc_v1_token() {
        let (api_base, api_srv) = spawn_mock_server(move |req| {
            if req.method == "GET" && req.target == "/oidc/.well-known/oauth-authorization-server" {
                return (404, "Not Found", vec![], b"{}".to_vec());
            }
            if req.method == "POST" && req.target == "/oidc/v1/token" {
                assert!(req.body.contains("grant_type=refresh_token"));
                let body = serde_json::json!({
                    "access_token": "u2m-fallback-access",
                    "refresh_token": "u2m-fallback-refresh",
                    "expires_in": 3600
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            if req.method == "POST" && req.target == "/api/2.0/sql/statements" {
                assert_eq!(
                    req.headers.get("authorization").map(String::as_str),
                    Some("Bearer u2m-fallback-access")
                );
                let body = serde_json::json!({
                    "statement_id": "s-u2m-fb",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "1", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["1"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            (404, "Not Found", vec![], b"{}".to_vec())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::OAuthU2mPkce);
        let secrets = ResolvedSecrets {
            oauth_refresh_token: Some("seed-refresh".into()),
            ..Default::default()
        };
        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();
        driver.close().await.unwrap();
        api_srv.abort();
    }

    #[test]
    fn databricks_chunk_client_ignores_mtls_client_cert_and_escapes_spark_strings() {
        // 1. Chunk client must build cleanly even when mTLS client_cert_path is configured.
        let mut tls = manta_core::connection::TlsConfig {
            enabled: true,
            ..Default::default()
        };
        tls.client_cert_path = Some(std::path::PathBuf::from("/nonexistent/databricks-client.pem"));
        tls.client_key_secret_ref = Some("client-key-secret-ref".into());
        assert!(
            build_chunk_client(&tls).is_ok(),
            "chunk client must clear client_cert_path/client_key_secret_ref so mTLS connections do not fail"
        );

        // 2. Databricks/Spark SQL string literal escaping uses \' alongside \\, \n, \r, \0.
        assert_eq!(quote_sql_string("O'Brien"), "'O\\'Brien'");
        assert_eq!(quote_sql_string("a\\b\nc\rd\0"), "'a\\\\b\\nc\\rd'");
        let sql = format!(
            "SELECT * FROM `main`.`default`.`users` WHERE name = {}",
            quote_sql_string("O'Brien")
        );
        let cls = QueryClassifier::classify(EngineKind::Databricks, &sql);
        assert_eq!(cls.kind, StatementKind::Read);
        assert_eq!(cls.statement_count, 1);

        // 3. quote_databricks_object omits catalog when schema is None (catalog is sent in payload).
        assert_eq!(quote_databricks_object(Some("main"), None, "events"), "`events`");
        assert_eq!(
            quote_databricks_object(Some("main"), Some("default"), "events"),
            "`main`.`default`.`events`"
        );
        assert_eq!(
            quote_databricks_object(None, Some("default"), "events"),
            "`default`.`events`"
        );

        // 4. Loopback http:// external link must be rejected when base URL is https://.
        assert!(
            validate_external_link_url("http://127.0.0.1:9000/chunk", "https://localhost:8443")
                .is_err()
        );
        assert!(
            validate_external_link_url("http://127.0.0.1:9000/chunk", "http://127.0.0.1:8080")
                .is_ok()
        );
    }

    #[tokio::test]
    async fn databricks_truncated_manifest_downloads_all_external_links_and_tracks_omitted_chunk_index()
    {
        let proxy_auth_seen = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let proxy_auth_srv = proxy_auth_seen.clone();

        let (chunk_base, chunk_srv) = spawn_mock_server(move |req| {
            proxy_auth_srv
                .lock()
                .unwrap()
                .push(req.headers.get("proxy-authorization").cloned());
            if req.target == "/ext-a" {
                (200, "OK", vec![], r#"[["1","a"]]"#.as_bytes().to_vec())
            } else if req.target == "/ext-b" {
                (200, "OK", vec![], r#"[["2","b"]]"#.as_bytes().to_vec())
            } else {
                (404, "Not Found", vec![], b"{}".to_vec())
            }
        })
        .await;

        let chunk_base_s = chunk_base.clone();
        let fetched_chunk_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let fetched_chunk_paths_s = fetched_chunk_paths.clone();

        let (api_base, api_srv) = spawn_mock_server(move |req| {
            if req.method == "POST" && req.target == "/api/2.0/sql/statements" {
                let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
                let sql = payload["statement"].as_str().unwrap_or("");
                if sql == "SELECT 1" {
                    let body = serde_json::json!({
                        "statement_id": "s-ping",
                        "status": { "state": "SUCCEEDED" },
                        "manifest": { "schema": { "columns": [{ "name": "1", "type_name": "INT" }] }, "total_chunk_count": 1 },
                        "result": { "chunk_index": 0, "data_array": [["1"]] }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }
                if sql.contains("truncated_two_links") {
                    let body = serde_json::json!({
                        "statement_id": "s-trunc-links",
                        "status": { "state": "SUCCEEDED" },
                        "manifest": {
                            "truncated": true,
                            "total_chunk_count": 2,
                            "schema": {
                                "columns": [
                                    { "name": "id", "type_name": "INT" },
                                    { "name": "tag", "type_name": "STRING" }
                                ]
                            }
                        },
                        "result": {
                            "external_links": [
                                {
                                    "chunk_index": 0,
                                    "external_link": format!("{chunk_base_s}/ext-a"),
                                    "http_headers": { "Proxy-Authorization": "Basic leak-me-not" }
                                },
                                {
                                    "chunk_index": 1,
                                    "external_link": format!("{chunk_base_s}/ext-b")
                                }
                            ]
                        }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }
                if sql.contains("omitted_chunk_index") {
                    // Proto3 default-zero omitted: no `chunk_index` and no `next_chunk_index`!
                    let body = serde_json::json!({
                        "statement_id": "s-omitted-ci",
                        "status": { "state": "SUCCEEDED" },
                        "manifest": {
                            "total_chunk_count": 2,
                            "schema": { "columns": [{ "name": "n", "type_name": "INT" }] }
                        },
                        "result": {
                            "data_array": [["10"]]
                        }
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }
            }
            if req.method == "GET" && req.target.starts_with("/api/2.0/sql/statements/s-omitted-ci/result/chunks/") {
                fetched_chunk_paths_s.lock().unwrap().push(req.target.clone());
                if req.target.ends_with("/1") {
                    // Chunk 1 also omits `chunk_index` and `next_chunk_index`!
                    let body = serde_json::json!({
                        "data_array": [["20"]]
                    })
                    .to_string();
                    return (200, "OK", vec![], body.into_bytes());
                }
            }
            (404, "Not Found", vec![], b"{}".to_vec())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::Pat);
        let secrets = ResolvedSecrets {
            access_token: Some("pat-chunks".into()),
            ..Default::default()
        };
        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        // Part A: manifest.truncated == true with limit == None must still download BOTH links!
        let res = driver
            .execute_read("main", "SELECT * FROM truncated_two_links", None)
            .await
            .unwrap();
        assert!(res.truncated, "manifest.truncated must propagate to result.truncated");
        assert_eq!(
            res.rows,
            vec![
                vec![Value::Int(1), Value::Text("a".into())],
                vec![Value::Int(2), Value::Text("b".into())],
            ]
        );
        assert!(
            proxy_auth_seen.lock().unwrap().iter().all(Option::is_none),
            "Proxy-Authorization must be stripped from external link headers"
        );

        // Part B: omitted chunk_index & next_chunk_index with total_chunk_count=2
        let omitted_res = driver
            .execute_read("main", "SELECT * FROM omitted_chunk_index", None)
            .await
            .unwrap();
        assert_eq!(omitted_res.rows, vec![vec![Value::Int(10)], vec![Value::Int(20)]]);
        {
            let paths = fetched_chunk_paths.lock().unwrap();
            assert_eq!(
                *paths,
                vec!["/api/2.0/sql/statements/s-omitted-ci/result/chunks/1"],
                "must fetch chunk 1 exactly once and never re-fetch chunk 0"
            );
        }

        // Also verify stream_read tracks omitted chunk_index without re-fetching chunk 0!
        fetched_chunk_paths.lock().unwrap().clear();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let sent = driver
            .stream_read(
                "main",
                ReadSource::Query("SELECT * FROM omitted_chunk_index".into()),
                10,
                tx,
            )
            .await
            .unwrap();
        assert_eq!(sent, 2);
        let mut streamed = Vec::new();
        while let Some(batch) = rx.recv().await {
            if let ReadBatch::Rows(r) = batch {
                streamed.extend(r);
            }
        }
        assert_eq!(streamed, vec![vec![Value::Int(10)], vec![Value::Int(20)]]);
        assert_eq!(
            *fetched_chunk_paths.lock().unwrap(),
            vec!["/api/2.0/sql/statements/s-omitted-ci/result/chunks/1"]
        );

        driver.close().await.unwrap();
        api_srv.abort();
        chunk_srv.abort();
    }

    #[tokio::test]
    async fn databricks_import_rows_propagates_fatal_auth_and_honors_skip_on_column_mismatch() {
        let auth_mode_401 = Arc::new(AtomicBool::new(true));
        let auth_mode_401_s = auth_mode_401.clone();
        let insert_attempts = Arc::new(AtomicUsize::new(0));
        let insert_attempts_s = insert_attempts.clone();

        let (api_base, api_srv) = spawn_mock_server(move |req| {
            let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap_or_default();
            let sql = payload["statement"].as_str().unwrap_or("");
            if sql == "SELECT 1" {
                let body = serde_json::json!({
                    "statement_id": "s-imp-ping",
                    "status": { "state": "SUCCEEDED" },
                    "manifest": { "schema": { "columns": [{ "name": "1", "type_name": "INT" }] }, "total_chunk_count": 1 },
                    "result": { "chunk_index": 0, "data_array": [["1"]] }
                })
                .to_string();
                return (200, "OK", vec![], body.into_bytes());
            }
            insert_attempts_s.fetch_add(1, Ordering::SeqCst);
            if auth_mode_401_s.load(Ordering::SeqCst) {
                return (
                    401,
                    "Unauthorized",
                    vec![],
                    r#"{"error_code":"UNAUTHENTICATED","message":"token revoked"}"#
                        .as_bytes()
                        .to_vec(),
                );
            }
            let body = serde_json::json!({
                "statement_id": "s-imp-ok",
                "status": { "state": "SUCCEEDED" },
                "manifest": { "schema": { "columns": [{ "name": "num_affected_rows", "type_name": "LONG" }] }, "total_chunk_count": 1 },
                "result": { "chunk_index": 0, "data_array": [["1"]] }
            })
            .to_string();
            (200, "OK", vec![], body.into_bytes())
        })
        .await;

        let cfg = databricks_cfg(DatabricksAuthMode::Pat);
        let secrets = ResolvedSecrets {
            access_token: Some("pat-imp".into()),
            ..Default::default()
        };
        let driver = DatabricksDriver::connect_with_overrides(
            &cfg,
            &secrets,
            test_ssh(),
            None,
            ConnectOverrides {
                base_url: Some(&api_base),
                token_url: None,
            },
        )
        .await
        .unwrap();

        // Part A: fatal MantaError::Auth must propagate immediately with zero per-row retries!
        let (tx_a, rx_a) = tokio::sync::mpsc::channel(4);
        let (ptx_a, _prx_a) = tokio::sync::mpsc::channel(4);
        tx_a.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Int(1), Value::Text("a".into())],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(2), Value::Text("b".into())],
            },
        ]))
        .await
        .unwrap();
        tx_a.send(ImportBatchMsg::Finish).await.unwrap();
        let err = driver
            .import_rows(
                "main",
                RowImportPlan {
                    target_table: "default.events".into(),
                    columns: vec!["id".into(), "label".into()],
                    create_table_sql: None,
                    single_transaction: false,
                    on_error: RowErrorPolicy::Skip,
                },
                rx_a,
                ptx_a,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Auth(_)), "expected Auth error, got {err:?}");
        assert_eq!(
            insert_attempts.load(Ordering::SeqCst),
            1,
            "fatal Auth error on batch must NOT fall back to per-row retries"
        );

        // Part B: column-count mismatch on row 2 under RowErrorPolicy::Skip records FailedRow and inserts valid rows!
        auth_mode_401.store(false, Ordering::SeqCst);
        insert_attempts.store(0, Ordering::SeqCst);

        let (tx_b, rx_b) = tokio::sync::mpsc::channel(4);
        let (ptx_b, mut prx_b) = tokio::sync::mpsc::channel(4);
        tx_b.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Int(1), Value::Text("good1".into())],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(2)], // mismatched column count!
            },
            ImportedRow {
                row_number: 3,
                values: vec![Value::Int(3), Value::Text("good3".into())],
            },
        ]))
        .await
        .unwrap();
        tx_b.send(ImportBatchMsg::Finish).await.unwrap();

        let outcome = driver
            .import_rows(
                "main",
                RowImportPlan {
                    target_table: "default.events".into(),
                    columns: vec!["id".into(), "label".into()],
                    create_table_sql: None,
                    single_transaction: false,
                    on_error: RowErrorPolicy::Skip,
                },
                rx_b,
                ptx_b,
            )
            .await
            .unwrap();
        assert_eq!(outcome.inserted, 2);
        assert_eq!(outcome.failed_count, 1);
        assert!(outcome.fatal_error.is_none());
        let prog = prx_b.recv().await.unwrap();
        assert_eq!(prog.inserted, 2);
        assert_eq!(prog.failed.len(), 1);
        assert_eq!(prog.failed[0].row_number, 2);
        assert_eq!(insert_attempts.load(Ordering::SeqCst), 2);

        driver.close().await.unwrap();
        api_srv.abort();
    }
}
