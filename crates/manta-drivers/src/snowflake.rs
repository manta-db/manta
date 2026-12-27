//! Snowflake dual-transport driver:
//! - `SqlApiV2Transport` (`/api/v2/statements`, multi-partition `GET ?partition=N`, `POST /cancel`)
//!   for `KeyPair` (RS256 JWT), `Pat`, and `OAuthPkce`.
//! - `SessionV1Transport` (`/session/v1/login-request`, `/session/token-request` single-flight
//!   renewal, `/queries/v1/query-request`, gzipped S3 JSON chunk download, `/queries/v1/abort-request`)
//!   for `BrowserSso` and `Password`.

use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use flate2::read::GzDecoder;
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{
    ConnectionConfig, EngineKind, EngineOptions, ResolvedSecrets, SnowflakeAuthMode,
};
use manta_core::driver::{
    CellEdit, ColumnInfo, DataModel, DriverAdapter, DriverCapabilities, FailedRow, FailedStatement,
    ImportBatchMsg, OAuthTokenSet, ObjectSchema, PageRequest, QueryResult, ReadBatch, ReadSource,
    RoutineDefinition, RoutineInfo, RoutineKind, RowErrorPolicy, RowImportOutcome, RowImportPlan,
    RowImportProgress, RowMutation, SchemaSummary, ScriptRunResult, ScriptStatementOutcome,
    SortDirection, SortSpec, SqlChunk, SqlImportOutcome, SqlImportProgress, SqlStreamMsg,
    TokenPersistFn, Value, script_sql_preview,
};
use manta_core::{MantaError, Result};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;

use crate::cloud_auth::{rsa_spki_sha256_fingerprint, sign_rs256_jwt};
use crate::http::{
    AsyncCancelGuard, AsyncJobPoller, DEFAULT_CONNECT_TIMEOUT, HttpResponse,
    MAX_HTTP_RESPONSE_BYTES, MantaHttpClient, PollOutcome, sanitize_reqwest_error,
};
use crate::oauth::{OAuthProviderConfig, OAuthSession, REFRESH_LEEWAY_SECS};
use crate::sql_util::quote_ident;
use crate::ssh::SshTunnelManager;

const CLIENT_APP_ID: &str = "Manta";
const CLIENT_USER_AGENT: &str = concat!("manta/", env!("CARGO_PKG_VERSION"));
const KEYPAIR_JWT_TTL_SECS: i64 = 3_540; // 59 minutes (Snowflake max 60 min)
const DEFAULT_V1_SESSION_SECS: u64 = 3_600;
const IMPORT_BATCH_ROWS: usize = 500;
const IMPORT_BATCH_MAX_SQL_BYTES: usize = 512 * 1024;
const MAX_ERROR_SNIPPET_CHARS: usize = 400;

/// Snowflake driver adapter routing across SQL REST API v2 and Session v1 transports.
pub struct SnowflakeDriver {
    transport: Box<dyn SnowflakeTransport>,
    default_database: Option<String>,
    default_schema: Option<String>,
    cancels_fired: Arc<AtomicU64>,
    closed: AtomicBool,
}

impl fmt::Debug for SnowflakeDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnowflakeDriver")
            .field("transport", &self.transport)
            .field("default_database", &self.default_database)
            .field("default_schema", &self.default_schema)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish()
    }
}

#[async_trait]
trait SnowflakeTransport: Send + Sync + fmt::Debug {
    fn supports_cross_request_transactions(&self) -> bool;

    async fn execute_sql(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult>;

    async fn stream_sql(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64>;

    async fn close(&self) -> Result<()>;
}

struct ExtractedSnowflakeOptions {
    account: String,
    warehouse: Option<String>,
    role: Option<String>,
    schema: Option<String>,
    auth_mode: SnowflakeAuthMode,
    oauth_client_id: Option<String>,
    oauth_redirect_port: Option<u16>,
    oauth_scope: Option<String>,
}

struct ResolvedEndpoint {
    account_name: String,
    account_host: String,
    remote_host: String,
    remote_port: u16,
    tls_enabled: bool,
}

impl SnowflakeDriver {
    /// Connects to Snowflake using the configured `EngineOptions::Snowflake` transport and auth mode.
    pub async fn connect(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
        token_persist: Option<TokenPersistFn>,
    ) -> Result<Self> {
        Self::connect_with_base_url(cfg, secrets, ssh, token_persist, None).await
    }

    /// Connects with an optional `base_url_override` (used for loopback mock servers in tests).
    async fn connect_with_base_url(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        ssh: Arc<SshTunnelManager>,
        token_persist: Option<TokenPersistFn>,
        base_url_override: Option<&str>,
    ) -> Result<Self> {
        let opts = extract_snowflake_options(cfg)?;
        let endpoint = resolve_endpoint(cfg, &opts.account, base_url_override)?;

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

        let default_database = clean_opt(cfg.default_database.as_deref()).map(str::to_string);
        let default_schema = clean_opt(opts.schema.as_deref())
            .or_else(|| cfg.engine.spec().default_schema)
            .map(str::to_string);
        let warehouse = clean_opt(opts.warehouse.as_deref()).map(str::to_string);
        let role = clean_opt(opts.role.as_deref()).map(str::to_string);
        let username = clean_opt(cfg.username.as_deref()).map(str::to_string);
        let cancels_fired = Arc::new(AtomicU64::new(0));

        let transport: Box<dyn SnowflakeTransport> = match opts.auth_mode {
            SnowflakeAuthMode::KeyPair | SnowflakeAuthMode::Pat | SnowflakeAuthMode::OAuthPkce => {
                let auth = V2Auth::resolve(
                    opts.auth_mode,
                    &endpoint.account_name,
                    &endpoint.account_host,
                    username.as_deref(),
                    opts.oauth_client_id.as_deref(),
                    opts.oauth_redirect_port,
                    opts.oauth_scope.as_deref(),
                    secrets,
                    token_persist,
                    http.base_url(),
                )?;
                Box::new(SqlApiV2Transport {
                    http,
                    auth: Arc::new(auth),
                    default_database: default_database.clone(),
                    default_schema: default_schema.clone(),
                    warehouse,
                    role,
                    poller: AsyncJobPoller::new(),
                    active_queries: Arc::new(Mutex::new(HashMap::new())),
                    cancels_fired: cancels_fired.clone(),
                })
            }
            SnowflakeAuthMode::BrowserSso | SnowflakeAuthMode::Password => {
                let v1 = SessionV1Transport::connect(
                    &cfg_eff,
                    http,
                    opts.auth_mode,
                    &endpoint.account_name,
                    username.as_deref(),
                    default_database.as_deref(),
                    default_schema.as_deref(),
                    warehouse.as_deref(),
                    role.as_deref(),
                    secrets,
                    token_persist,
                    cancels_fired.clone(),
                )
                .await?;
                Box::new(v1)
            }
        };

        let driver = Self {
            transport,
            default_database,
            default_schema,
            cancels_fired,
            closed: AtomicBool::new(false),
        };

        // Liveness and credential verification.
        driver
            .execute_read_internal(driver.default_database.as_deref(), "SELECT 1", Some(1))
            .await?;

        Ok(driver)
    }

    /// Number of server-side query cancellations fired (test/diagnostic hook).
    #[doc(hidden)]
    pub fn cancels_fired(&self) -> u64 {
        self.cancels_fired.load(Ordering::SeqCst)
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
        let classification = QueryClassifier::classify(EngineKind::Snowflake, sql);
        if classification.kind != StatementKind::Read || classification.statement_count != 1 {
            return Err(MantaError::QueryRejected(format!(
                "Snowflake read-only execution rejected a non-read or multi-statement query: {}",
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

    async fn execute_read_internal(
        &self,
        database: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        self.ensure_open()?;
        Self::validate_read_query(sql)?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.transport
            .execute_sql(database, self.default_schema.as_deref(), clean, limit)
            .await
    }

    async fn execute_write_internal(
        &self,
        database: Option<&str>,
        sql: &str,
    ) -> Result<QueryResult> {
        self.ensure_open()?;
        let clean = Self::prepare_statement_sql(sql)?;
        self.transport
            .execute_sql(database, self.default_schema.as_deref(), clean, None)
            .await
    }
}

#[async_trait]
impl DriverAdapter for SnowflakeDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::Snowflake
    }

    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            data_model: DataModel::Tabular,
            supports_schemas: true,
            supports_transactions: self.transport.supports_cross_request_transactions(),
            supports_explain: true,
            supports_cancel: true,
            supports_inline_edit: false,
            supports_pagination: true,
        }
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        let res = self
            .execute_read_internal(self.default_database.as_deref(), "SHOW DATABASES", None)
            .await?;
        let name_idx = res
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case("name"))
            .unwrap_or(0);
        Ok(res
            .rows
            .into_iter()
            .filter_map(|row| row.into_iter().nth(name_idx))
            .filter_map(|v| match v {
                Value::Null => None,
                other => {
                    let s = other.to_string();
                    let trimmed = s.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                }
            })
            .collect())
    }

    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        self.ensure_open()?;
        let (obj_db, schema_opt, table_name) = match object {
            Some(obj) => {
                let (d, s, t) = split_object(obj);
                (d, s, Some(t))
            }
            None => (None, None, None),
        };
        let db = obj_db
            .map(str::to_string)
            .or_else(|| self.effective_database(database).map(str::to_string))
            .ok_or_else(|| MantaError::Driver("no Snowflake database selected".into()))?;

        let quoted_db = quote_ident(EngineKind::Snowflake, &db.replace('\0', ""));
        let obj_predicate = match (schema_opt, table_name) {
            (Some(sch), Some(tbl)) => format!(
                " AND UPPER(TABLE_SCHEMA) = UPPER({}) AND UPPER(TABLE_NAME) = UPPER({})",
                quote_snowflake_literal(sch),
                quote_snowflake_literal(tbl)
            ),
            (None, Some(tbl)) => {
                format!(" AND UPPER(TABLE_NAME) = UPPER({})", quote_snowflake_literal(tbl))
            }
            _ => String::new(),
        };

        let tables_sql = format!(
            "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE \
             FROM {quoted_db}.INFORMATION_SCHEMA.TABLES \
             WHERE UPPER(TABLE_SCHEMA) <> 'INFORMATION_SCHEMA'{obj_predicate} \
             ORDER BY TABLE_SCHEMA, TABLE_NAME"
        );
        let columns_sql = format!(
            "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, DATA_TYPE, IS_NULLABLE, COLUMN_DEFAULT \
             FROM {quoted_db}.INFORMATION_SCHEMA.COLUMNS \
             WHERE UPPER(TABLE_SCHEMA) <> 'INFORMATION_SCHEMA'{obj_predicate} \
             ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION"
        );

        let (tables_res, cols_res) = tokio::try_join!(
            self.execute_read_internal(Some(&db), &tables_sql, None),
            self.execute_read_internal(Some(&db), &columns_sql, None)
        )?;

        let mut cols_by_table: HashMap<(String, String), Vec<ColumnInfo>> = HashMap::new();
        for row in cols_res.rows {
            if row.len() < 5 {
                continue;
            }
            let table_schema = row[0].to_string();
            if table_schema.eq_ignore_ascii_case("INFORMATION_SCHEMA") {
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
            if table_schema.eq_ignore_ascii_case("INFORMATION_SCHEMA") {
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
            database: db,
            objects,
        })
    }

    async fn list_routines(&self, database: &str) -> Result<Vec<RoutineInfo>> {
        self.ensure_open()?;
        let Some(db) = self.effective_database(database) else {
            return Ok(Vec::new());
        };
        let quoted_db = quote_ident(EngineKind::Snowflake, &db.replace('\0', ""));

        let fn_sql = format!(
            "SELECT FUNCTION_SCHEMA, FUNCTION_NAME, ARGUMENT_SIGNATURE \
             FROM {quoted_db}.INFORMATION_SCHEMA.FUNCTIONS \
             WHERE UPPER(FUNCTION_SCHEMA) <> 'INFORMATION_SCHEMA' \
             ORDER BY FUNCTION_SCHEMA, FUNCTION_NAME"
        );
        let proc_sql = format!(
            "SELECT PROCEDURE_SCHEMA, PROCEDURE_NAME, ARGUMENT_SIGNATURE \
             FROM {quoted_db}.INFORMATION_SCHEMA.PROCEDURES \
             WHERE UPPER(PROCEDURE_SCHEMA) <> 'INFORMATION_SCHEMA' \
             ORDER BY PROCEDURE_SCHEMA, PROCEDURE_NAME"
        );

        let mut routines = Vec::new();
        for (sql, kind) in [
            (fn_sql, RoutineKind::Function),
            (proc_sql, RoutineKind::Procedure),
        ] {
            match self.execute_read_internal(Some(db), &sql, None).await {
                Ok(res) => {
                    for row in res.rows {
                        if row.len() < 2 {
                            continue;
                        }
                        let schema = match &row[0] {
                            Value::Null => None,
                            v => {
                                let s = v.to_string();
                                (!s.trim().is_empty()).then_some(s)
                            }
                        };
                        let name = row[1].to_string();
                        if name.trim().is_empty() {
                            continue;
                        }
                        let signature = row.get(2).and_then(|v| match v {
                            Value::Null => None,
                            other => {
                                let s = other.to_string();
                                (!s.trim().is_empty()).then_some(s)
                            }
                        });
                        routines.push(RoutineInfo {
                            kind,
                            schema,
                            name,
                            signature,
                            table: None,
                        });
                    }
                }
                Err(e @ (MantaError::Auth(_) | MantaError::Connection(_))) => return Err(e),
                Err(_) => {}
            }
        }
        Ok(routines)
    }

    async fn routine_definition(
        &self,
        database: &str,
        routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        self.ensure_open()?;
        let Some(db) = self.effective_database(database) else {
            return Ok(None);
        };
        let quoted_db = quote_ident(EngineKind::Snowflake, &db.replace('\0', ""));
        let (table, prefix, extra_cols) = match routine.kind {
            RoutineKind::Function => ("FUNCTIONS", "FUNCTION", ", FUNCTION_LANGUAGE"),
            RoutineKind::Procedure => ("PROCEDURES", "PROCEDURE", ""),
            _ => return Ok(None),
        };
        let schema_clause = match routine.schema.as_deref().and_then(|s| clean_opt(Some(s))) {
            Some(s) => format!(
                " AND UPPER({prefix}_SCHEMA) = UPPER({})",
                quote_snowflake_literal(s)
            ),
            None => String::new(),
        };
        let sql = format!(
            "SELECT {prefix}_DEFINITION, DATA_TYPE{extra_cols} \
             FROM {quoted_db}.INFORMATION_SCHEMA.{table} \
             WHERE UPPER({prefix}_NAME) = UPPER({}){schema_clause}",
            quote_snowflake_literal(&routine.name)
        );

        let res = self.execute_read_internal(Some(db), &sql, Some(1)).await?;
        let Some(row) = res.rows.first() else {
            return Ok(None);
        };
        let ddl = row.first().and_then(|v| match v {
            Value::Null => None,
            other => {
                let s = other.to_string();
                (!s.trim().is_empty()).then_some(s)
            }
        });
        let mut properties = Vec::new();
        if let Some(ret) = row.get(1).filter(|v| !matches!(v, Value::Null)) {
            properties.push(("returns".into(), ret.to_string()));
        }
        if let Some(lang) = row.get(2).filter(|v| !matches!(v, Value::Null)) {
            properties.push(("language".into(), lang.to_string()));
        }
        Ok(Some(RoutineDefinition { ddl, properties }))
    }

    async fn view_definition(
        &self,
        database: &str,
        schema: Option<&str>,
        name: &str,
    ) -> Result<Option<String>> {
        self.ensure_open()?;
        let (obj_db, split_schema, bare_name) = match clean_opt(schema) {
            Some(s) => (None, Some(s), name.trim()),
            None => {
                let (d, s, n) = split_object(name);
                (d, s.or(self.default_schema.as_deref()), n)
            }
        };
        let db = obj_db
            .or_else(|| self.effective_database(database))
            .ok_or_else(|| MantaError::Driver("no Snowflake database selected".into()))?;
        let quoted_db = quote_ident(EngineKind::Snowflake, &db.replace('\0', ""));
        let schema_clause = match split_schema {
            Some(s) => format!(
                " AND UPPER(TABLE_SCHEMA) = UPPER({})",
                quote_snowflake_literal(s)
            ),
            None => String::new(),
        };
        let sql = format!(
            "SELECT VIEW_DEFINITION \
             FROM {quoted_db}.INFORMATION_SCHEMA.VIEWS \
             WHERE UPPER(TABLE_NAME) = UPPER({}){schema_clause}",
            quote_snowflake_literal(bare_name)
        );
        let res = self.execute_read_internal(Some(db), &sql, Some(1)).await?;
        let Some(row) = res.rows.first() else {
            return Ok(None);
        };
        Ok(row.first().and_then(|v| match v {
            Value::Null => None,
            other => {
                let s = other.to_string();
                (!s.trim().is_empty()).then_some(s)
            }
        }))
    }

    async fn fetch_page(&self, database: &str, req: PageRequest) -> Result<QueryResult> {
        self.ensure_open()?;
        let (obj_db, split_schema, table) = split_object(&req.object);
        let schema = split_schema.or(self.default_schema.as_deref());
        let db = obj_db.or_else(|| self.effective_database(database));
        let (page_sql, count_sql) = build_snowflake_page_sql(db, schema, table, &req);

        // Layer 2 read safety guard: classify both statements BEFORE any HTTP POST.
        Self::validate_read_query(&page_sql)?;
        Self::validate_read_query(&count_sql)?;

        let mut page = self
            .transport
            .execute_sql(db, schema, &page_sql, None)
            .await?;

        if let Ok(cnt) = self
            .transport
            .execute_sql(db, schema, &count_sql, Some(1))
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
        let (sql, db, schema) = match source {
            ReadSource::Query(sql) => (
                sql,
                self.effective_database(database).map(str::to_string),
                self.default_schema.clone(),
            ),
            ReadSource::Object {
                object,
                filter,
                sort,
            } => {
                let (obj_db, split_schema, table) = split_object(&object);
                let schema = split_schema
                    .or(self.default_schema.as_deref())
                    .map(str::to_string);
                let db = obj_db
                    .map(str::to_string)
                    .or_else(|| self.effective_database(database).map(str::to_string));
                (
                    build_snowflake_select_sql(
                        db.as_deref(),
                        schema.as_deref(),
                        table,
                        filter.as_deref(),
                        &sort,
                    ),
                    db,
                    schema,
                )
            }
        };
        Self::validate_read_query(&sql)?;
        let clean = Self::prepare_statement_sql(&sql)?;
        self.transport
            .stream_sql(db.as_deref(), schema.as_deref(), clean, batch, tx)
            .await
    }

    async fn execute_write(&self, database: &str, statement: &str) -> Result<QueryResult> {
        let db = self.effective_database(database);
        self.execute_write_internal(db, statement).await
    }

    async fn apply_edits(&self, _database: &str, _table: &str, _edits: &[CellEdit]) -> Result<u64> {
        Err(MantaError::Unsupported(
            "Snowflake does not support inline cell editing; use the Query editor instead".into(),
        ))
    }

    async fn apply_mutations(
        &self,
        _database: &str,
        _table: &str,
        _mutations: &[RowMutation],
    ) -> Result<u64> {
        Err(MantaError::Unsupported(
            "Snowflake does not support transactional row mutations; use the Query editor instead"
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
        if !self.transport.supports_cross_request_transactions() {
            if plan.single_transaction {
                return Err(MantaError::Unsupported(
                    "Snowflake SQL REST API v2 is stateless across HTTP requests and does not support single-transaction row import; disable single_transaction or use ExternalBrowser/Password session auth"
                        .into(),
                ));
            }
            if plan.on_error == RowErrorPolicy::Rollback {
                return Err(MantaError::Unsupported(
                    "Snowflake SQL REST API v2 is stateless across HTTP requests and does not support rollback row-import policy; use StopKeep or Skip"
                        .into(),
                ));
            }
        }
        if plan.columns.is_empty() {
            return Err(MantaError::QueryRejected(
                "import requires at least one column".into(),
            ));
        }

        let (obj_db, split_schema, table) = split_object(&plan.target_table);
        let schema = split_schema.or(self.default_schema.as_deref());
        let db = obj_db.or_else(|| self.effective_database(database));

        if let Some(ddl) = &plan.create_table_sql {
            self.execute_write_internal(db, ddl).await?;
        }

        if plan.single_transaction {
            self.execute_write_internal(db, "BEGIN").await?;
        }

        let mut inserted = 0u64;
        let mut failed_count = 0u64;

        loop {
            let batch = match rx.recv().await {
                None => {
                    if plan.single_transaction {
                        let _ = self.execute_write_internal(db, "ROLLBACK").await;
                    }
                    return Err(MantaError::Cancelled);
                }
                Some(ImportBatchMsg::Finish) => {
                    if plan.single_transaction {
                        self.execute_write_internal(db, "COMMIT").await?;
                    }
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
                let batch_sql =
                    build_snowflake_batch_insert_sql(db, schema, table, &plan.columns, &row_slices)?;

                let batch_ok = if batch_sql.len() <= IMPORT_BATCH_MAX_SQL_BYTES {
                    self.execute_write_internal(db, &batch_sql).await.is_ok()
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
                        if plan.single_transaction {
                            let _ = self.execute_write_internal(db, "ROLLBACK").await;
                        }
                        return Err(MantaError::Cancelled);
                    }
                    continue;
                }

                // Fallback row-by-row when batch fails or exceeds SQL payload limit.
                let mut step_ok = 0u64;
                let mut step_failed = Vec::new();
                let mut last_rn = slice.first().map_or(0, |r| r.row_number);
                for row in slice {
                    let one_sql = build_snowflake_batch_insert_sql(
                        db,
                        schema,
                        table,
                        &plan.columns,
                        &[row.values.as_slice()],
                    )?;
                    match self.execute_write_internal(db, &one_sql).await {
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
                                    if step_ok > 0 && plan.on_error == RowErrorPolicy::StopKeep {
                                        let _ = progress_tx
                                            .send(RowImportProgress {
                                                inserted: step_ok,
                                                failed: Vec::new(),
                                                last_row_number: last_rn,
                                            })
                                            .await;
                                    }
                                    let rolled_back = if plan.single_transaction {
                                        let _ = self.execute_write_internal(db, "ROLLBACK").await;
                                        true
                                    } else {
                                        false
                                    };
                                    return Ok(RowImportOutcome {
                                        inserted: if rolled_back { 0 } else { inserted },
                                        failed_count: failed_count + 1,
                                        rolled_back,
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
                    if plan.single_transaction {
                        let _ = self.execute_write_internal(db, "ROLLBACK").await;
                    }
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
        if single_transaction && !self.transport.supports_cross_request_transactions() {
            return Err(MantaError::Unsupported(
                "Snowflake SQL REST API v2 is stateless across HTTP requests and does not support single-transaction SQL import; disable single_transaction or use ExternalBrowser/Password session auth"
                    .into(),
            ));
        }
        let db = self.effective_database(database);

        if single_transaction {
            self.execute_write_internal(db, "BEGIN").await?;
        }

        let mut executed = 0u64;
        let mut failed_count = 0u64;

        loop {
            match rx.recv().await {
                None => {
                    if single_transaction {
                        let _ = self.execute_write_internal(db, "ROLLBACK").await;
                    }
                    return Err(MantaError::Cancelled);
                }
                Some(SqlStreamMsg::Finish) => {
                    if single_transaction {
                        self.execute_write_internal(db, "COMMIT").await?;
                    }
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
                                if single_transaction {
                                    let _ = self.execute_write_internal(db, "ROLLBACK").await;
                                }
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
                                    if single_transaction {
                                        let _ = self.execute_write_internal(db, "ROLLBACK").await;
                                    }
                                    return Err(MantaError::Cancelled);
                                }
                            } else {
                                let rolled_back = if single_transaction {
                                    let _ = self.execute_write_internal(db, "ROLLBACK").await;
                                    true
                                } else {
                                    false
                                };
                                return Ok(SqlImportOutcome {
                                    executed: if rolled_back { 0 } else { executed },
                                    failed_count,
                                    rolled_back,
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
        if wrap_tx && !self.transport.supports_cross_request_transactions() {
            return Err(MantaError::Unsupported(
                "Snowflake SQL REST API v2 is stateless across HTTP requests; run scripts without wrap_tx or use ExternalBrowser/Password session transport"
                    .into(),
            ));
        }
        if statements.is_empty() {
            return Ok(ScriptRunResult::default());
        }

        let db = self.effective_database(database);
        let start = Instant::now();

        if wrap_tx {
            self.execute_write_internal(db, "BEGIN").await?;
        }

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
            let res = match self
                .transport
                .execute_sql(db, self.default_schema.as_deref(), clean, row_limit)
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    if wrap_tx {
                        let _ = self.execute_write_internal(db, "ROLLBACK").await;
                    }
                    return Err(MantaError::Driver(format!(
                        "Statement #{stmt_num} failed: {e}"
                    )));
                }
            };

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

        if wrap_tx {
            self.execute_write_internal(db, "COMMIT").await?;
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
        self.transport.close().await
    }
}

// ============================================================================
// Transport 1: SQL REST API v2 (`/api/v2/statements`)
// ============================================================================

struct CachedJwt {
    token: String,
    expires_at: i64,
}

enum V2Auth {
    KeyPair {
        private_key_pem: String,
        iss: String,
        sub: String,
        cached: tokio::sync::Mutex<Option<CachedJwt>>,
    },
    Pat {
        token: String,
    },
    OAuthPkce {
        session: Arc<OAuthSession>,
        provider: OAuthProviderConfig,
    },
}

impl fmt::Debug for V2Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyPair { iss, sub, .. } => f
                .debug_struct("KeyPair")
                .field("iss", iss)
                .field("sub", sub)
                .field("private_key_pem", &"<redacted>")
                .finish(),
            Self::Pat { .. } => f
                .debug_struct("Pat")
                .field("token", &"<redacted>")
                .finish(),
            Self::OAuthPkce { provider, .. } => f
                .debug_struct("OAuthPkce")
                .field("provider", provider)
                .field("session", &"<redacted>")
                .finish(),
        }
    }
}

impl V2Auth {
    #[allow(clippy::too_many_arguments)]
    fn resolve(
        mode: SnowflakeAuthMode,
        account_name: &str,
        account_host: &str,
        username: Option<&str>,
        oauth_client_id: Option<&str>,
        oauth_redirect_port: Option<u16>,
        oauth_scope: Option<&str>,
        secrets: &ResolvedSecrets,
        token_persist: Option<TokenPersistFn>,
        http_base_url: &str,
    ) -> Result<Self> {
        match mode {
            SnowflakeAuthMode::KeyPair => {
                let user = clean_opt(username).ok_or_else(|| {
                    MantaError::Auth("Snowflake Key-Pair auth requires a username".into())
                })?;
                let pem = secrets
                    .private_key_pem
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        MantaError::Auth(
                            "Snowflake Key-Pair auth requires an unencrypted PKCS#8 private key PEM"
                                .into(),
                        )
                    })?;
                if pem.contains("BEGIN ENCRYPTED PRIVATE KEY") {
                    return Err(MantaError::Auth(
                        "Passphrase-encrypted PKCS#8 keys are not supported directly; convert to unencrypted PKCS#8 PEM (`openssl pkcs8 -topk8 -nocrypt`)"
                            .into(),
                    ));
                }
                let fp = rsa_spki_sha256_fingerprint(pem)?;
                let acct_upper = account_name.to_ascii_uppercase();
                let user_upper = user.to_ascii_uppercase();
                let sub = format!("{acct_upper}.{user_upper}");
                let iss = format!("{sub}.{fp}");
                Ok(Self::KeyPair {
                    private_key_pem: pem.to_string(),
                    iss,
                    sub,
                    cached: tokio::sync::Mutex::new(None),
                })
            }
            SnowflakeAuthMode::Pat => {
                let raw = secrets
                    .access_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        MantaError::Auth(
                            "Snowflake PAT authentication requires an access token".into(),
                        )
                    })?;
                validate_token_header_value("PAT", raw)?;
                Ok(Self::Pat {
                    token: raw.to_string(),
                })
            }
            SnowflakeAuthMode::OAuthPkce => {
                let client_id = clean_opt(oauth_client_id).ok_or_else(|| {
                    MantaError::Auth("Snowflake OAuth PKCE requires an OAuth Client ID".into())
                })?;
                let mut provider = OAuthProviderConfig::snowflake(
                    account_host,
                    client_id,
                    secrets.client_secret.as_deref(),
                    oauth_scope,
                    oauth_redirect_port,
                )?;
                let base = http_base_url.trim_end_matches('/');
                provider.authorize_url = format!("{base}/oauth/authorize");
                provider.token_url = format!("{base}/oauth/token-request");
                let session = Arc::new(OAuthSession::from_secrets(secrets, token_persist)?);
                Ok(Self::OAuthPkce { session, provider })
            }
            SnowflakeAuthMode::BrowserSso | SnowflakeAuthMode::Password => Err(MantaError::Auth(
                "v1 session auth mode cannot be used with SQL API v2 transport".into(),
            )),
        }
    }

    const fn token_type_header(&self) -> &'static str {
        match self {
            Self::KeyPair { .. } => "KEYPAIR_JWT",
            Self::Pat { .. } => "PROGRAMMATIC_ACCESS_TOKEN",
            Self::OAuthPkce { .. } => "OAUTH",
        }
    }

    async fn bearer_token(&self, http: &MantaHttpClient) -> Result<String> {
        match self {
            Self::KeyPair {
                private_key_pem,
                iss,
                sub,
                cached,
            } => {
                let mut guard = cached.lock().await;
                let now = now_unix_secs();
                if let Some(c) = guard.as_ref()
                    && now.saturating_add(REFRESH_LEEWAY_SECS) < c.expires_at
                {
                    return Ok(c.token.clone());
                }
                let exp = now.saturating_add(KEYPAIR_JWT_TTL_SECS);
                let claims = serde_json::json!({
                    "iss": iss,
                    "sub": sub,
                    "iat": now,
                    "exp": exp,
                });
                let jwt = sign_rs256_jwt(private_key_pem, &claims)?;
                *guard = Some(CachedJwt {
                    token: jwt.clone(),
                    expires_at: exp,
                });
                Ok(jwt)
            }
            Self::Pat { token } => Ok(token.clone()),
            Self::OAuthPkce { session, provider } => {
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
            Self::KeyPair { cached, .. } => {
                *cached.lock().await = None;
                self.bearer_token(http).await.map(Some)
            }
            Self::Pat { .. } => Ok(None),
            Self::OAuthPkce { session, provider } => session
                .refresh_after_unauthorized(http, provider, failed_token)
                .await
                .map(Some),
        }
    }
}

#[derive(Clone)]
struct SqlApiV2Transport {
    http: Arc<MantaHttpClient>,
    auth: Arc<V2Auth>,
    default_database: Option<String>,
    default_schema: Option<String>,
    warehouse: Option<String>,
    role: Option<String>,
    poller: AsyncJobPoller,
    active_queries: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    cancels_fired: Arc<AtomicU64>,
}

impl fmt::Debug for SqlApiV2Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqlApiV2Transport")
            .field("base_url", &self.http.base_url())
            .field("auth", &self.auth)
            .field("default_database", &self.default_database)
            .field("default_schema", &self.default_schema)
            .field("warehouse", &self.warehouse)
            .field("role", &self.role)
            .finish()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V2StatementResponse {
    #[serde(default)]
    result_set_meta_data: Option<V2ResultSetMetaData>,
    #[serde(default)]
    data: Option<Vec<Vec<serde_json::Value>>>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    sql_state: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    statement_handle: Option<String>,
    #[serde(default)]
    stats: Option<V2Stats>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V2ResultSetMetaData {
    #[serde(default)]
    partition_info: Option<Vec<V2PartitionInfo>>,
    #[serde(default)]
    row_type: Option<Vec<V2RowType>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V2PartitionInfo {}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V2RowType {
    name: String,
    #[serde(rename = "type", default)]
    col_type: String,
    #[serde(default)]
    nullable: Option<bool>,
    #[serde(default)]
    scale: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V2Stats {
    #[serde(default)]
    num_rows_inserted: Option<u64>,
    #[serde(default)]
    num_rows_updated: Option<u64>,
    #[serde(default)]
    num_rows_deleted: Option<u64>,
}

#[derive(Debug, Clone)]
struct ColumnMeta {
    info: ColumnInfo,
    scale: Option<i64>,
}

impl SqlApiV2Transport {
    async fn send_authed_json(
        &self,
        method: reqwest::Method,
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
                .header("X-Snowflake-Authorization-Token-Type", self.auth.token_type_header())
                .bearer_auth(&token);
            if let Some(json) = body {
                req = req.header(CONTENT_TYPE, "application/json").json(json);
            }
            let resp = self.http.send_bounded(req, retry_idempotent).await?;
            if resp.status == StatusCode::UNAUTHORIZED
                && attempt == 0
                && let Some(fresh) = self.auth.refresh_on_unauthorized(&self.http, &token).await?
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
        database: Option<&str>,
        schema: Option<&str>,
        sql: &str,
    ) -> Result<(StatusCode, V2StatementResponse)> {
        let mut payload = serde_json::Map::new();
        payload.insert("statement".into(), serde_json::Value::String(sql.into()));
        payload.insert("timeout".into(), serde_json::json!(0));
        if let Some(db) = database
            .and_then(|s| clean_opt(Some(s)))
            .or(self.default_database.as_deref())
        {
            payload.insert("database".into(), serde_json::Value::String(db.into()));
        }
        if let Some(sch) = schema
            .and_then(|s| clean_opt(Some(s)))
            .or(self.default_schema.as_deref())
        {
            payload.insert("schema".into(), serde_json::Value::String(sch.into()));
        }
        if let Some(wh) = self.warehouse.as_deref() {
            payload.insert("warehouse".into(), serde_json::Value::String(wh.into()));
        }
        if let Some(role) = self.role.as_deref() {
            payload.insert("role".into(), serde_json::Value::String(role.into()));
        }
        payload.insert(
            "parameters".into(),
            serde_json::json!({
                "BINARY_OUTPUT_FORMAT": "HEX",
                "DATE_OUTPUT_FORMAT": "YYYY-MM-DD",
                "TIME_OUTPUT_FORMAT": "HH24:MI:SS",
                "TIMESTAMP_OUTPUT_FORMAT": "YYYY-MM-DD HH24:MI:SS.FF3 TZHTZM",
                "TIMESTAMP_LTZ_OUTPUT_FORMAT": "YYYY-MM-DD HH24:MI:SS.FF3 TZHTZM",
                "TIMESTAMP_NTZ_OUTPUT_FORMAT": "YYYY-MM-DD HH24:MI:SS.FF3",
                "TIMESTAMP_TZ_OUTPUT_FORMAT": "YYYY-MM-DD HH24:MI:SS.FF3 TZHTZM",
                "JSON_INDENT": 0
            }),
        );

        let url = self.http.url("/api/v2/statements");
        let resp = self
            .send_authed_json(
                reqwest::Method::POST,
                &url,
                Some(&serde_json::Value::Object(payload)),
                false,
            )
            .await?;
        self.decode_v2_response(resp)
    }

    async fn get_statement_page(
        &self,
        handle: &str,
        partition: Option<usize>,
    ) -> Result<(StatusCode, V2StatementResponse)> {
        validate_handle(handle)?;
        let path = match partition {
            Some(p) => format!("/api/v2/statements/{handle}?partition={p}"),
            None => format!("/api/v2/statements/{handle}"),
        };
        let url = self.http.url(&path);
        let resp = self
            .send_authed_json(reqwest::Method::GET, &url, None, true)
            .await?;
        self.decode_v2_response(resp)
    }

    fn decode_v2_response(&self, resp: HttpResponse) -> Result<(StatusCode, V2StatementResponse)> {
        if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(v2_auth_error(&resp));
        }

        if resp.status == StatusCode::ACCEPTED {
            let parsed: V2StatementResponse = resp.json()?;
            return Ok((resp.status, parsed));
        }

        if !resp.is_success() {
            if let Ok(parsed) = resp.json::<V2StatementResponse>()
                && parsed.message.is_some()
            {
                return Err(v2_driver_error(&parsed, resp.status));
            }
            let snippet = sanitize_snippet(&resp.text_lossy());
            return Err(MantaError::Driver(format!(
                "Snowflake HTTP {}: {}",
                resp.status.as_u16(),
                if snippet.is_empty() {
                    "empty error response".to_string()
                } else {
                    snippet
                }
            )));
        }

        let parsed: V2StatementResponse = resp.json()?;
        if is_v2_in_progress(&parsed, resp.status) {
            return Ok((StatusCode::ACCEPTED, parsed));
        }
        if let Some(code) = parsed.code.as_deref()
            && code != "090001"
            && parsed.result_set_meta_data.is_none()
            && parsed.data.is_none()
            && parsed.message.is_some()
        {
            return Err(v2_driver_error(&parsed, resp.status));
        }
        Ok((resp.status, parsed))
    }

    fn arm_handle_cancel(&self, handle: &str) -> Result<(Arc<AtomicBool>, AsyncCancelGuard)> {
        validate_handle(handle)?;
        let done_flag = Arc::new(AtomicBool::new(false));
        {
            self.active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(handle.to_string(), done_flag.clone());
        }
        let guard = make_v2_cancel_guard(
            self.http.clone(),
            self.auth_clone_for_cancel(),
            handle.to_string(),
            done_flag.clone(),
            self.active_queries.clone(),
            self.cancels_fired.clone(),
        );
        Ok((done_flag, guard))
    }

    fn untrack(&self, handle: &str, done_flag: &AtomicBool) {
        done_flag.store(true, Ordering::SeqCst);
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(handle);
    }

    fn claim_cancel(&self, handle: &str, done_flag: &AtomicBool) -> bool {
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(handle);
        !done_flag.swap(true, Ordering::SeqCst)
    }

    fn auth_clone_for_cancel(&self) -> V2CancelAuth {
        match self.auth.as_ref() {
            V2Auth::KeyPair {
                private_key_pem,
                iss,
                sub,
                ..
            } => V2CancelAuth::KeyPair {
                private_key_pem: private_key_pem.clone(),
                iss: iss.clone(),
                sub: sub.clone(),
            },
            V2Auth::Pat { token } => V2CancelAuth::Pat {
                token: token.clone(),
            },
            V2Auth::OAuthPkce { session, provider } => V2CancelAuth::OAuthPkce {
                session: session.clone(),
                provider: provider.clone(),
            },
        }
    }
}

#[derive(Clone)]
enum V2CancelAuth {
    KeyPair {
        private_key_pem: String,
        iss: String,
        sub: String,
    },
    Pat {
        token: String,
    },
    OAuthPkce {
        session: Arc<OAuthSession>,
        provider: OAuthProviderConfig,
    },
}

impl V2CancelAuth {
    const fn token_type_header(&self) -> &'static str {
        match self {
            Self::KeyPair { .. } => "KEYPAIR_JWT",
            Self::Pat { .. } => "PROGRAMMATIC_ACCESS_TOKEN",
            Self::OAuthPkce { .. } => "OAUTH",
        }
    }

    async fn bearer_token(&self, http: &MantaHttpClient) -> Result<String> {
        match self {
            Self::KeyPair {
                private_key_pem,
                iss,
                sub,
            } => {
                let now = now_unix_secs();
                let claims = serde_json::json!({
                    "iss": iss,
                    "sub": sub,
                    "iat": now,
                    "exp": now.saturating_add(KEYPAIR_JWT_TTL_SECS),
                });
                sign_rs256_jwt(private_key_pem, &claims)
            }
            Self::Pat { token } => Ok(token.clone()),
            Self::OAuthPkce { session, provider } => {
                session.valid_access_token(http, provider).await
            }
        }
    }
}

fn make_v2_cancel_guard(
    http: Arc<MantaHttpClient>,
    auth: V2CancelAuth,
    handle: String,
    done_flag: Arc<AtomicBool>,
    active_queries: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    cancels_fired: Arc<AtomicU64>,
) -> AsyncCancelGuard {
    AsyncCancelGuard::new(move || async move {
        active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&handle);
        if !done_flag.swap(true, Ordering::SeqCst) {
            send_v2_cancel(&http, &auth, &handle, &cancels_fired).await;
        }
    })
}

async fn send_v2_cancel(
    http: &MantaHttpClient,
    auth: &V2CancelAuth,
    handle: &str,
    cancels_fired: &AtomicU64,
) {
    if validate_handle(handle).is_err() {
        return;
    }
    cancels_fired.fetch_add(1, Ordering::SeqCst);
    let Ok(token) = auth.bearer_token(http).await else {
        return;
    };
    let url = http.url(&format!("/api/v2/statements/{handle}/cancel"));
    let req = http
        .client()
        .post(url)
        .header(ACCEPT, "application/json")
        .header(USER_AGENT, CLIENT_USER_AGENT)
        .header("X-Snowflake-Authorization-Token-Type", auth.token_type_header())
        .bearer_auth(token);
    let _ = http.send_bounded(req, false).await;
}

#[async_trait]
impl SnowflakeTransport for SqlApiV2Transport {
    fn supports_cross_request_transactions(&self) -> bool {
        false
    }

    async fn execute_sql(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        let start = Instant::now();
        let (status1, resp1) = self.post_statement(database, schema, sql).await?;
        let handle = resp1.statement_handle.clone();

        if is_v2_in_progress(&resp1, status1) {
            let handle = handle.ok_or_else(|| {
                MantaError::Driver("Snowflake 202 Accepted missing statementHandle".into())
            })?;
            let (done_flag, guard) = self.arm_handle_cancel(&handle)?;

            enum Phase {
                Polling,
                Partition(usize, usize),
            }
            struct PollState {
                phase: Phase,
                col_meta: Vec<ColumnMeta>,
                rows: Vec<Vec<Value>>,
                truncated: bool,
                rows_affected: u64,
            }

            let initial = PollState {
                phase: Phase::Polling,
                col_meta: Vec::new(),
                rows: Vec::new(),
                truncated: false,
                rows_affected: 0,
            };
            let transport = self.clone();
            let handle_ref = handle.clone();
            let done_ref = done_flag.clone();
            let final_state = self
                .poller
                .poll_with_state(initial, guard, move |state| {
                    let transport = transport.clone();
                    let handle_ref = handle_ref.clone();
                    let done_ref = done_ref.clone();
                    Box::pin(async move {
                        match state.phase {
                            Phase::Polling => {
                                let (st, page) = match transport
                                    .get_statement_page(&handle_ref, None)
                                    .await
                                {
                                    Ok(p) => p,
                                    Err(e) => {
                                        transport.untrack(&handle_ref, &done_ref);
                                        return Err(e);
                                    }
                                };
                                if is_v2_in_progress(&page, st) {
                                    return Ok(PollOutcome::Pending);
                                }
                                let meta = page.result_set_meta_data.as_ref();
                                state.col_meta = v2_columns(meta);
                                state.rows_affected = v2_rows_affected(page.stats.as_ref());
                                if let Some(data) = page.data {
                                    append_rows(
                                        &state.col_meta,
                                        data,
                                        limit,
                                        &mut state.rows,
                                        &mut state.truncated,
                                    );
                                }
                                let total_parts = v2_partition_count(meta);
                                if state.truncated || total_parts <= 1 {
                                    transport.untrack(&handle_ref, &done_ref);
                                    return Ok(PollOutcome::Complete(std::mem::replace(
                                        state,
                                        PollState {
                                            phase: Phase::Polling,
                                            col_meta: Vec::new(),
                                            rows: Vec::new(),
                                            truncated: false,
                                            rows_affected: 0,
                                        },
                                    )));
                                }
                                state.phase = Phase::Partition(1, total_parts);
                                Ok(PollOutcome::Continue)
                            }
                            Phase::Partition(idx, total) => {
                                let (_st, page) = match transport
                                    .get_statement_page(&handle_ref, Some(idx))
                                    .await
                                {
                                    Ok(p) => p,
                                    Err(e) => {
                                        transport.untrack(&handle_ref, &done_ref);
                                        return Err(e);
                                    }
                                };
                                if let Some(data) = page.data {
                                    append_rows(
                                        &state.col_meta,
                                        data,
                                        limit,
                                        &mut state.rows,
                                        &mut state.truncated,
                                    );
                                }
                                let next = idx + 1;
                                if state.truncated || next >= total {
                                    transport.untrack(&handle_ref, &done_ref);
                                    Ok(PollOutcome::Complete(std::mem::replace(
                                        state,
                                        PollState {
                                            phase: Phase::Polling,
                                            col_meta: Vec::new(),
                                            rows: Vec::new(),
                                            truncated: false,
                                            rows_affected: 0,
                                        },
                                    )))
                                } else {
                                    state.phase = Phase::Partition(next, total);
                                    Ok(PollOutcome::Continue)
                                }
                            }
                        }
                    })
                })
                .await?;

            return Ok(QueryResult {
                columns: final_state.col_meta.into_iter().map(|c| c.info).collect(),
                rows: final_state.rows,
                rows_affected: final_state.rows_affected,
                execution_time_ms: start.elapsed().as_millis() as u64,
                truncated: final_state.truncated,
                total_count: None,
                row_ids: Vec::new(),
            });
        }

        // Synchronous 200 OK
        let meta = resp1.result_set_meta_data.as_ref();
        let col_meta = v2_columns(meta);
        let rows_affected = v2_rows_affected(resp1.stats.as_ref());
        let mut rows = Vec::new();
        let mut truncated = false;
        if let Some(data) = resp1.data {
            append_rows(&col_meta, data, limit, &mut rows, &mut truncated);
        }

        let total_parts = v2_partition_count(meta);
        if !truncated && total_parts > 1 {
            let handle = handle.ok_or_else(|| {
                MantaError::Driver(
                    "Snowflake multi-partition response missing statementHandle".into(),
                )
            })?;
            let (done_flag, mut guard) = self.arm_handle_cancel(&handle)?;
            for p_idx in 1..total_parts {
                let res = self.get_statement_page(&handle, Some(p_idx)).await;
                let (_st, page) = match res {
                    Ok(p) => p,
                    Err(e) => {
                        self.untrack(&handle, &done_flag);
                        guard.finish();
                        return Err(e);
                    }
                };
                if let Some(data) = page.data {
                    append_rows(&col_meta, data, limit, &mut rows, &mut truncated);
                }
                if truncated {
                    break;
                }
            }
            self.untrack(&handle, &done_flag);
            guard.finish();
        }

        Ok(QueryResult {
            columns: col_meta.into_iter().map(|c| c.info).collect(),
            rows,
            rows_affected,
            execution_time_ms: start.elapsed().as_millis() as u64,
            truncated,
            total_count: None,
            row_ids: Vec::new(),
        })
    }

    async fn stream_sql(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        let batch = batch.max(1);
        let (status1, mut page0) = self.post_statement(database, schema, sql).await?;
        let handle = page0.statement_handle.clone();

        let (done_flag, mut guard) = if is_v2_in_progress(&page0, status1) {
            let handle = handle.as_deref().ok_or_else(|| {
                MantaError::Driver("Snowflake 202 Accepted missing statementHandle".into())
            })?;
            let (df, g) = self.arm_handle_cancel(handle)?;
            let handle_owned = handle.to_string();
            let df_clone = df.clone();
            let completed = self
                .poller
                .poll(g, move || {
                    let h = handle_owned.clone();
                    let df_inner = df_clone.clone();
                    async move {
                        let (st, p) = match self.get_statement_page(&h, None).await {
                            Ok(v) => v,
                            Err(e) => {
                                self.untrack(&h, &df_inner);
                                return Err(e);
                            }
                        };
                        if is_v2_in_progress(&p, st) {
                            Ok(PollOutcome::Pending)
                        } else {
                            Ok(PollOutcome::Complete(p))
                        }
                    }
                })
                .await?;
            page0 = completed;
            // Re-arm for remaining partitions if needed; untrack completed single-partition queries immediately.
            if v2_partition_count(page0.result_set_meta_data.as_ref()) > 1 {
                let g2 = make_v2_cancel_guard(
                    self.http.clone(),
                    self.auth_clone_for_cancel(),
                    handle.to_string(),
                    df.clone(),
                    self.active_queries.clone(),
                    self.cancels_fired.clone(),
                );
                (Some(df), g2)
            } else {
                self.untrack(handle, &df);
                (None, AsyncCancelGuard::disarmed())
            }
        } else if v2_partition_count(page0.result_set_meta_data.as_ref()) > 1 {
            let h = handle.as_deref().ok_or_else(|| {
                MantaError::Driver("Snowflake multi-partition missing statementHandle".into())
            })?;
            let (df, g) = self.arm_handle_cancel(h)?;
            (Some(df), g)
        } else {
            (None, AsyncCancelGuard::disarmed())
        };

        let meta = page0.result_set_meta_data.as_ref();
        let col_meta = v2_columns(meta);
        let col_infos: Vec<ColumnInfo> = col_meta.iter().map(|c| c.info.clone()).collect();
        if tx.send(ReadBatch::Columns(col_infos)).await.is_err() {
            if let (Some(h), Some(df)) = (handle.as_deref(), done_flag.as_deref())
                && self.claim_cancel(h, df)
            {
                send_v2_cancel(&self.http, &self.auth_clone_for_cancel(), h, &self.cancels_fired)
                    .await;
            }
            guard.finish();
            return Ok(0);
        }

        let mut sent = 0u64;
        let mut pending = Vec::with_capacity(batch);
        if let Some(data) = page0.data
            && !emit_stream_rows(&tx, &col_meta, data, batch, &mut pending, &mut sent).await
        {
            if let (Some(h), Some(df)) = (handle.as_deref(), done_flag.as_deref())
                && self.claim_cancel(h, df)
            {
                send_v2_cancel(&self.http, &self.auth_clone_for_cancel(), h, &self.cancels_fired)
                    .await;
            }
            guard.finish();
            return Ok(sent);
        }

        let total_parts = v2_partition_count(meta);
        if total_parts > 1
            && let Some(h) = handle.as_deref()
        {
            for p_idx in 1..total_parts {
                let (_st, page) = match self.get_statement_page(h, Some(p_idx)).await {
                    Ok(p) => p,
                    Err(e) => {
                        if let Some(df) = done_flag.as_deref() {
                            self.untrack(h, df);
                        }
                        guard.finish();
                        return Err(e);
                    }
                };
                if let Some(data) = page.data
                    && !emit_stream_rows(&tx, &col_meta, data, batch, &mut pending, &mut sent).await
                {
                    if let Some(df) = done_flag.as_deref()
                        && self.claim_cancel(h, df)
                    {
                        send_v2_cancel(
                            &self.http,
                            &self.auth_clone_for_cancel(),
                            h,
                            &self.cancels_fired,
                        )
                        .await;
                    }
                    guard.finish();
                    return Ok(sent);
                }
            }
        }

        if !pending.is_empty() {
            let n = pending.len() as u64;
            if tx.send(ReadBatch::Rows(pending)).await.is_ok() {
                sent += n;
            }
        }
        if let (Some(h), Some(df)) = (handle.as_deref(), done_flag.as_deref()) {
            self.untrack(h, df);
        }
        guard.finish();
        Ok(sent)
    }

    async fn close(&self) -> Result<()> {
        let handles: Vec<(String, Arc<AtomicBool>)> = {
            self.active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .collect()
        };
        let cancel_auth = self.auth_clone_for_cancel();
        for (handle, done_flag) in handles {
            if !done_flag.swap(true, Ordering::SeqCst) {
                send_v2_cancel(&self.http, &cancel_auth, &handle, &self.cancels_fired).await;
            }
        }
        Ok(())
    }
}

fn is_v2_in_progress(resp: &V2StatementResponse, status: StatusCode) -> bool {
    status == StatusCode::ACCEPTED || matches!(resp.code.as_deref(), Some("333334" | "333333"))
}

fn v2_columns(meta: Option<&V2ResultSetMetaData>) -> Vec<ColumnMeta> {
    meta.and_then(|m| m.row_type.as_ref())
        .map(|cols| {
            cols.iter()
                .map(|c| ColumnMeta {
                    info: ColumnInfo {
                        name: c.name.clone(),
                        data_type: c.col_type.clone(),
                        nullable: c.nullable.unwrap_or(true),
                        ..Default::default()
                    },
                    scale: c.scale,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn v2_partition_count(meta: Option<&V2ResultSetMetaData>) -> usize {
    meta.and_then(|m| m.partition_info.as_ref())
        .map(Vec::len)
        .unwrap_or(1)
        .max(1)
}

fn v2_rows_affected(stats: Option<&V2Stats>) -> u64 {
    stats
        .map(|s| {
            s.num_rows_inserted
                .unwrap_or(0)
                .saturating_add(s.num_rows_updated.unwrap_or(0))
                .saturating_add(s.num_rows_deleted.unwrap_or(0))
        })
        .unwrap_or(0)
}

fn v2_auth_error(resp: &HttpResponse) -> MantaError {
    let msg = resp
        .json::<V2StatementResponse>()
        .ok()
        .and_then(|p| p.message)
        .map(|m| sanitize_snippet(&m))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("HTTP {}", resp.status.as_u16()));
    MantaError::Auth(format!("Snowflake authentication failed: {msg}"))
}

fn v2_driver_error(resp: &V2StatementResponse, status: StatusCode) -> MantaError {
    let is_auth = resp.sql_state.as_deref().is_some_and(|s| s.starts_with("28"));
    let code = resp
        .code
        .as_deref()
        .map(|c| format!(" (code {c})"))
        .unwrap_or_default();
    let msg = resp
        .message
        .as_deref()
        .map(sanitize_snippet)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
    let full = format!("Snowflake{code}: {msg}");
    if is_auth {
        MantaError::Auth(full)
    } else {
        MantaError::Driver(full)
    }
}

// ============================================================================
// Transport 2: Session / Query v1 (`/session/v1/*`, `/queries/v1/*`)
// ============================================================================

#[derive(Clone)]
struct V1SessionState {
    session_token: String,
    master_token: Option<String>,
    session_expires_at: i64,
    sequence_id: u64,
    current_database: Option<String>,
    current_schema: Option<String>,
}

impl fmt::Debug for V1SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("V1SessionState")
            .field("session_token", &"<redacted>")
            .field(
                "master_token",
                &if self.master_token.is_some() {
                    "<redacted>"
                } else {
                    "<none>"
                },
            )
            .field("session_expires_at", &self.session_expires_at)
            .field("sequence_id", &self.sequence_id)
            .field("current_database", &self.current_database)
            .field("current_schema", &self.current_schema)
            .finish()
    }
}

#[derive(Clone)]
enum V1PasswordFallback {
    None,
    Password {
        account_name: String,
        username: String,
        password: String,
        login_query_params: Vec<(String, String)>,
    },
}

impl fmt::Debug for V1PasswordFallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Password {
                account_name,
                username,
                ..
            } => f
                .debug_struct("Password")
                .field("account_name", account_name)
                .field("username", username)
                .field("password", &"<redacted>")
                .finish(),
        }
    }
}

struct ActiveV1Query {
    sql_text: String,
    done_flag: Arc<AtomicBool>,
}

struct SessionV1Transport {
    http: Arc<MantaHttpClient>,
    chunk_client: Client,
    session: Arc<tokio::sync::Mutex<V1SessionState>>,
    context_lock: tokio::sync::Mutex<()>,
    token_persist: Option<TokenPersistFn>,
    pw_fallback: V1PasswordFallback,
    poller: AsyncJobPoller,
    active_queries: Arc<Mutex<HashMap<String, ActiveV1Query>>>,
    cancels_fired: Arc<AtomicU64>,
}

impl fmt::Debug for SessionV1Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionV1Transport")
            .field("base_url", &self.http.base_url())
            .field("pw_fallback", &self.pw_fallback)
            .field("has_token_persist", &self.token_persist.is_some())
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct V1Envelope<T> {
    data: Option<T>,
    #[serde(default)]
    code: Option<serde_json::Value>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    success: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1SessionInfo {
    #[serde(default)]
    database_name: Option<String>,
    #[serde(default)]
    schema_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1LoginData {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    master_token: Option<String>,
    #[serde(default)]
    validity_in_seconds: Option<u64>,
    #[serde(default)]
    session_info: Option<V1SessionInfo>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1RenewData {
    #[serde(default)]
    session_token: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    master_token: Option<String>,
    #[serde(rename = "validityInSecondsSS", default)]
    validity_in_seconds_ss: Option<u64>,
    #[serde(default)]
    validity_in_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1QueryData {
    #[serde(default)]
    query_id: Option<String>,
    #[serde(default)]
    get_result_url: Option<String>,
    #[serde(default)]
    final_database_name: Option<String>,
    #[serde(default)]
    final_schema_name: Option<String>,
    #[serde(default)]
    rowtype: Option<Vec<V1RowType>>,
    #[serde(default)]
    rowset: Option<Vec<Vec<serde_json::Value>>>,
    #[serde(default)]
    chunks: Option<Vec<V1Chunk>>,
    #[serde(default)]
    chunk_headers: Option<HashMap<String, String>>,
    #[serde(default)]
    qrmk: Option<String>,
    #[serde(default)]
    stats: Option<V2Stats>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1RowType {
    name: String,
    #[serde(rename = "type", default)]
    col_type: String,
    #[serde(default)]
    nullable: Option<bool>,
    #[serde(default)]
    scale: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct V1Chunk {
    url: String,
}

#[derive(Deserialize)]
struct StoredSsoJson {
    #[serde(alias = "sessionToken", alias = "token")]
    session_token: Option<String>,
    #[serde(alias = "masterToken")]
    master_token: Option<String>,
    #[serde(alias = "sessionExpiresAt")]
    session_expires_at: Option<i64>,
}

impl SessionV1Transport {
    #[allow(clippy::too_many_arguments)]
    async fn connect(
        cfg: &ConnectionConfig,
        http: Arc<MantaHttpClient>,
        mode: SnowflakeAuthMode,
        account_name: &str,
        username: Option<&str>,
        database: Option<&str>,
        schema: Option<&str>,
        warehouse: Option<&str>,
        role: Option<&str>,
        secrets: &ResolvedSecrets,
        token_persist: Option<TokenPersistFn>,
        cancels_fired: Arc<AtomicU64>,
    ) -> Result<Self> {
        let mut tls_cfg = crate::tls::build_rustls_config(&cfg.tls, None)?;
        if tls_cfg.alpn_protocols.is_empty() {
            tls_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        }
        let chunk_client = Client::builder()
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .use_preconfigured_tls(tls_cfg)
            .build()
            .map_err(|e| MantaError::Connection(format!("failed to build S3 chunk client: {e}")))?;

        let (initial_state, pw_fallback) = match mode {
            SnowflakeAuthMode::BrowserSso => {
                let mut state = parse_browser_sso_secrets(secrets)?;
                state.current_database = clean_opt(database).map(str::to_string);
                state.current_schema = clean_opt(schema).map(str::to_string);
                (state, V1PasswordFallback::None)
            }
            SnowflakeAuthMode::Password => {
                let user = clean_opt(username)
                    .ok_or_else(|| {
                        MantaError::Auth("Snowflake Password auth requires a username".into())
                    })?
                    .to_string();
                let pw = secrets
                    .password
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        MantaError::Auth("Snowflake Password auth requires a password".into())
                    })?
                    .to_string();

                let mut qp = Vec::new();
                for (k, v) in [
                    ("warehouse", warehouse),
                    ("roleName", role),
                    ("databaseName", database),
                    ("schemaName", schema),
                ] {
                    if let Some(val) = clean_opt(v) {
                        qp.push((k.to_string(), val.to_string()));
                    }
                }
                let state = login_v1_password(&http, account_name, &user, &pw, &qp).await?;
                (
                    state,
                    V1PasswordFallback::Password {
                        account_name: account_name.to_string(),
                        username: user,
                        password: pw,
                        login_query_params: qp,
                    },
                )
            }
            SnowflakeAuthMode::KeyPair | SnowflakeAuthMode::Pat | SnowflakeAuthMode::OAuthPkce => {
                return Err(MantaError::Auth(
                    "SQL API v2 auth mode cannot be used with Session v1 transport".into(),
                ));
            }
        };

        Ok(Self {
            http,
            chunk_client,
            session: Arc::new(tokio::sync::Mutex::new(initial_state)),
            context_lock: tokio::sync::Mutex::new(()),
            token_persist,
            pw_fallback,
            poller: AsyncJobPoller::new(),
            active_queries: Arc::new(Mutex::new(HashMap::new())),
            cancels_fired,
        })
    }

    async fn current_token_and_seq(&self) -> Result<(String, u64)> {
        let mut guard = self.session.lock().await;
        let now = now_unix_secs();
        if guard.session_token.is_empty()
            || (guard.session_expires_at > 0
                && now.saturating_add(REFRESH_LEEWAY_SECS) >= guard.session_expires_at)
        {
            let failed = guard.session_token.clone();
            drop(guard);
            let renewed = self.renew_session_single_flight(&failed).await?;
            let mut guard2 = self.session.lock().await;
            guard2.sequence_id = guard2.sequence_id.saturating_add(1);
            return Ok((renewed, guard2.sequence_id));
        }
        guard.sequence_id = guard.sequence_id.saturating_add(1);
        Ok((guard.session_token.clone(), guard.sequence_id))
    }

    async fn try_renew_with_master(
        &self,
        guard: &V1SessionState,
        failed_token: &str,
        master: &str,
    ) -> Result<V1SessionState> {
        let url = self.http.url("/session/token-request");
        let req = self
            .http
            .client()
            .post(&url)
            .header(ACCEPT, "application/json")
            .header(CONTENT_TYPE, "application/json")
            .header(USER_AGENT, CLIENT_USER_AGENT)
            .header("Authorization", snowflake_auth_header(master)?)
            .json(&serde_json::json!({
                "requestType": "RENEW",
                "oldSessionToken": failed_token,
            }));
        let resp = self.http.send_bounded(req, false).await?;
        if !resp.is_success() {
            return Err(v1_auth_error(&resp, "Snowflake session renewal failed"));
        }
        let env: V1Envelope<V1RenewData> = resp.json()?;
        if !env.success {
            return Err(v1_envelope_error(
                env.code.as_ref(),
                env.message.as_deref(),
                "Snowflake session renewal rejected",
                true,
            ));
        }
        let data = env.data.ok_or_else(|| {
            MantaError::Auth("Snowflake token-request response missing `data`".into())
        })?;
        let new_sess = data
            .session_token
            .or(data.token)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                MantaError::Auth("Snowflake token-request missing `sessionToken`".into())
            })?;
        let new_master = data
            .master_token
            .filter(|s| !s.is_empty())
            .or_else(|| guard.master_token.clone());
        let ttl = i64::try_from(
            data.validity_in_seconds_ss
                .or(data.validity_in_seconds)
                .unwrap_or(DEFAULT_V1_SESSION_SECS),
        )
        .unwrap_or(i64::MAX);
        Ok(V1SessionState {
            session_token: new_sess,
            master_token: new_master,
            session_expires_at: now_unix_secs().saturating_add(ttl),
            sequence_id: guard.sequence_id,
            current_database: guard.current_database.clone(),
            current_schema: guard.current_schema.clone(),
        })
    }

    async fn renew_session_single_flight(&self, failed_token: &str) -> Result<String> {
        let mut guard = self.session.lock().await;
        let now = now_unix_secs();
        if !guard.session_token.is_empty()
            && guard.session_token != failed_token
            && (guard.session_expires_at == 0
                || now.saturating_add(REFRESH_LEEWAY_SECS) < guard.session_expires_at)
        {
            return Ok(guard.session_token.clone());
        }

        let mut updated_opt: Option<V1SessionState> = None;
        let mut renew_err: Option<MantaError> = None;
        if let Some(master) = guard.master_token.as_deref().filter(|s| !s.is_empty()) {
            match self.try_renew_with_master(&guard, failed_token, master).await {
                Ok(st) => updated_opt = Some(st),
                Err(e) => renew_err = Some(e),
            }
        }

        let updated = if let Some(st) = updated_opt {
            st
        } else if let V1PasswordFallback::Password {
            account_name,
            username,
            password,
            login_query_params,
        } = &self.pw_fallback
        {
            let mut effective_params: Vec<(String, String)> = login_query_params
                .iter()
                .filter(|(k, _)| k != "databaseName" && k != "schemaName")
                .cloned()
                .collect();
            if let Some(db) = guard.current_database.as_deref() {
                effective_params.push(("databaseName".to_string(), db.to_string()));
            }
            if let Some(sc) = guard.current_schema.as_deref() {
                effective_params.push(("schemaName".to_string(), sc.to_string()));
            }
            login_v1_password(
                &self.http,
                account_name,
                username,
                password,
                &effective_params,
            )
            .await?
        } else {
            return Err(renew_err.unwrap_or_else(|| {
                MantaError::Auth(
                    "Snowflake session expired and no master token is available — open Manta to sign in again"
                        .into(),
                )
            }));
        };

        *guard = updated.clone();
        drop(guard);

        if let Some(persist) = self.token_persist.clone()
            && let Some(master) = updated.master_token.clone()
        {
            let token_set = OAuthTokenSet {
                access_token: updated.session_token.clone(),
                refresh_token: Some(master),
                expires_at: updated.session_expires_at,
            };
            tokio::task::spawn_blocking(move || persist(token_set))
                .await
                .map_err(|e| {
                    MantaError::Auth(format!("failed to join Snowflake token persistence task: {e}"))
                })??;
        }

        Ok(updated.session_token)
    }

    async fn post_v1_query(&self, request_id: &str, sql: &str) -> Result<V1Envelope<V1QueryData>> {
        let (mut token, seq) = self.current_token_and_seq().await?;
        for attempt in 0..2 {
            let url = self
                .http
                .url(&format!("/queries/v1/query-request?requestId={request_id}"));
            let req = self
                .http
                .client()
                .post(&url)
                .header(ACCEPT, "application/json")
                .header(CONTENT_TYPE, "application/json")
                .header(USER_AGENT, CLIENT_USER_AGENT)
                .header("Authorization", snowflake_auth_header(&token)?)
                .json(&serde_json::json!({
                    "sqlText": sql,
                    "sequenceId": seq,
                    "queryContextDTO": { "entries": [] },
                    "parameters": {
                        "JSON_RESULT_FORMAT": "json",
                        "BINARY_OUTPUT_FORMAT": "HEX"
                    },
                    "describeOnly": false
                }));
            let resp = self.http.send_bounded(req, false).await?;
            if resp.status == StatusCode::UNAUTHORIZED && attempt == 0 {
                token = self.renew_session_single_flight(&token).await?;
                continue;
            }
            if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
                return Err(v1_auth_error(&resp, "Snowflake query authentication failed"));
            }
            if !resp.is_success() {
                if let Ok(env) = resp.json::<V1Envelope<serde_json::Value>>() {
                    if attempt == 0 && v1_code_str(env.code.as_ref()).as_deref() == Some("390112") {
                        token = self.renew_session_single_flight(&token).await?;
                        continue;
                    }
                    return Err(v1_envelope_error(
                        env.code.as_ref(),
                        env.message.as_deref(),
                        "Snowflake query failed",
                        false,
                    ));
                }
                return Err(v1_http_error(&resp));
            }
            let env: V1Envelope<V1QueryData> = resp.json()?;
            if attempt == 0 && v1_code_str(env.code.as_ref()).as_deref() == Some("390112") {
                token = self.renew_session_single_flight(&token).await?;
                continue;
            }
            if !env.success && !is_v1_in_progress(&env) {
                return Err(v1_envelope_error(
                    env.code.as_ref(),
                    env.message.as_deref(),
                    "Snowflake query rejected",
                    false,
                ));
            }
            return Ok(env);
        }
        unreachable!("loop returns within two attempts")
    }

    async fn poll_v1_result(&self, poll_url: &str) -> Result<V1Envelope<V1QueryData>> {
        for attempt in 0..2 {
            let token = {
                let guard = self.session.lock().await;
                guard.session_token.clone()
            };
            let req = self
                .http
                .client()
                .get(poll_url)
                .header(ACCEPT, "application/json")
                .header(USER_AGENT, CLIENT_USER_AGENT)
                .header("Authorization", snowflake_auth_header(&token)?);
            let resp = self.http.send_bounded(req, true).await?;
            if resp.status == StatusCode::UNAUTHORIZED && attempt == 0 {
                let _ = self.renew_session_single_flight(&token).await?;
                continue;
            }
            if matches!(resp.status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
                return Err(v1_auth_error(&resp, "Snowflake query poll authentication failed"));
            }
            if !resp.is_success() {
                return Err(v1_http_error(&resp));
            }
            let env: V1Envelope<V1QueryData> = resp.json()?;
            if attempt == 0 && v1_code_str(env.code.as_ref()).as_deref() == Some("390112") {
                let _ = self.renew_session_single_flight(&token).await?;
                continue;
            }
            if !env.success && !is_v1_in_progress(&env) {
                return Err(v1_envelope_error(
                    env.code.as_ref(),
                    env.message.as_deref(),
                    "Snowflake async query failed",
                    false,
                ));
            }
            return Ok(env);
        }
        unreachable!("loop returns within two attempts")
    }

    async fn download_s3_chunk(
        &self,
        chunk_url: &str,
        chunk_headers: Option<&HashMap<String, String>>,
        qrmk: Option<&str>,
    ) -> Result<Vec<Vec<serde_json::Value>>> {
        validate_s3_chunk_url(chunk_url, self.http.base_url())?;
        let mut req = self
            .chunk_client
            .get(chunk_url)
            .header(ACCEPT, "application/json, application/octet-stream");

        let mut has_sse_key = false;
        if let Some(hdrs) = chunk_headers {
            for (k, v) in hdrs {
                let trimmed_k = k.trim();
                let lower = trimmed_k.to_ascii_lowercase();
                // NEVER forward Authorization, Cookie, or Host to S3 presigned URLs.
                if matches!(lower.as_str(), "authorization" | "cookie" | "host") {
                    continue;
                }
                if lower == "x-amz-server-side-encryption-customer-key" {
                    has_sse_key = true;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(trimmed_k.as_bytes()),
                    HeaderValue::from_str(v.trim()),
                ) {
                    req = req.header(name, val);
                }
            }
        }
        if !has_sse_key
            && let Some(key) = qrmk.map(str::trim).filter(|s| !s.is_empty())
            && let Ok(val) = HeaderValue::from_str(key)
        {
            req = req
                .header("x-amz-server-side-encryption-customer-algorithm", "AES256")
                .header("x-amz-server-side-encryption-customer-key", val);
        }

        let mut resp = req.send().await.map_err(|e| {
            MantaError::Connection(format!(
                "Snowflake result chunk download failed: {}",
                sanitize_reqwest_error(e)
            ))
        })?;
        if !resp.status().is_success() {
            return Err(MantaError::Driver(format!(
                "Snowflake result chunk HTTP {}",
                resp.status().as_u16()
            )));
        }
        if let Some(len) = resp.content_length()
            && len > MAX_HTTP_RESPONSE_BYTES as u64
        {
            return Err(MantaError::Driver(format!(
                "Snowflake result chunk exceeded {} byte safety limit",
                MAX_HTTP_RESPONSE_BYTES
            )));
        }

        let mut raw = Vec::new();
        while let Some(part) = resp.chunk().await.map_err(|e| {
            MantaError::Driver(format!(
                "Snowflake result chunk stream error: {}",
                sanitize_reqwest_error(e)
            ))
        })? {
            if raw.len().saturating_add(part.len()) > MAX_HTTP_RESPONSE_BYTES {
                return Err(MantaError::Driver(format!(
                    "Snowflake result chunk exceeded {} byte safety limit",
                    MAX_HTTP_RESPONSE_BYTES
                )));
            }
            raw.extend_from_slice(&part);
        }

        let decoded_bytes = decode_maybe_gzip(&raw)?;
        parse_v1_chunk_rows(&decoded_bytes)
    }

    fn arm_v1_cancel(
        &self,
        request_id: &str,
        sql_text: &str,
    ) -> (Arc<AtomicBool>, AsyncCancelGuard) {
        let done_flag = Arc::new(AtomicBool::new(false));
        {
            self.active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    request_id.to_string(),
                    ActiveV1Query {
                        sql_text: sql_text.to_string(),
                        done_flag: done_flag.clone(),
                    },
                );
        }
        let guard = make_v1_cancel_guard(
            self.http.clone(),
            self.session.clone(),
            request_id.to_string(),
            sql_text.to_string(),
            done_flag.clone(),
            self.active_queries.clone(),
            self.cancels_fired.clone(),
        );
        (done_flag, guard)
    }

    fn untrack(&self, request_id: &str, done_flag: &AtomicBool) {
        done_flag.store(true, Ordering::SeqCst);
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(request_id);
    }

    fn claim_cancel(&self, request_id: &str, done_flag: &AtomicBool) -> bool {
        self.active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(request_id);
        !done_flag.swap(true, Ordering::SeqCst)
    }

    async fn update_session_context_from_data(&self, data: &V1QueryData) {
        if data.final_database_name.is_none() && data.final_schema_name.is_none() {
            return;
        }
        let mut guard = self.session.lock().await;
        if let Some(db) = data.final_database_name.as_deref().and_then(|s| clean_opt(Some(s))) {
            guard.current_database = Some(db.to_string());
        }
        if let Some(sc) = data.final_schema_name.as_deref().and_then(|s| clean_opt(Some(s))) {
            guard.current_schema = Some(sc.to_string());
        }
    }

    async fn ensure_v1_context(&self, database: Option<&str>, schema: Option<&str>) -> Result<()> {
        let req_db = clean_opt(database);
        let req_schema = clean_opt(schema);
        if req_db.is_none() && req_schema.is_none() {
            return Ok(());
        }
        {
            let guard = self.session.lock().await;
            let need_db = req_db.is_some_and(|d| {
                guard
                    .current_database
                    .as_deref()
                    .is_none_or(|cur| !cur.eq_ignore_ascii_case(d))
            });
            let need_schema = req_schema.is_some_and(|s| {
                need_db
                    || guard
                        .current_schema
                        .as_deref()
                        .is_none_or(|cur| !cur.eq_ignore_ascii_case(s))
            });
            if !need_db && !need_schema {
                return Ok(());
            }
        }

        let _ctx_guard = self.context_lock.lock().await;
        let need_db = {
            let guard = self.session.lock().await;
            req_db.filter(|d| {
                guard
                    .current_database
                    .as_deref()
                    .is_none_or(|cur| !cur.eq_ignore_ascii_case(d))
            })
        };
        if let Some(db) = need_db {
            let sql = format!("USE DATABASE {}", quote_ident(EngineKind::Snowflake, db));
            let req_id = uuid::Uuid::new_v4().to_string();
            let (data, df, mut g) = self.submit_and_poll_v1(&req_id, &sql).await?;
            self.untrack(&req_id, &df);
            g.finish();
            let mut guard = self.session.lock().await;
            guard.current_database = data
                .final_database_name
                .as_deref()
                .and_then(|s| clean_opt(Some(s)))
                .map(str::to_string)
                .or_else(|| Some(db.to_string()));
            guard.current_schema = data
                .final_schema_name
                .as_deref()
                .and_then(|s| clean_opt(Some(s)))
                .map(str::to_string);
        }

        let need_schema = {
            let guard = self.session.lock().await;
            req_schema.filter(|s| {
                guard
                    .current_schema
                    .as_deref()
                    .is_none_or(|cur| !cur.eq_ignore_ascii_case(s))
            })
        };
        if let Some(sc) = need_schema {
            let sql = format!("USE SCHEMA {}", quote_ident(EngineKind::Snowflake, sc));
            let req_id = uuid::Uuid::new_v4().to_string();
            let (data, df, mut g) = self.submit_and_poll_v1(&req_id, &sql).await?;
            self.untrack(&req_id, &df);
            g.finish();
            let mut guard = self.session.lock().await;
            if let Some(fdb) = data
                .final_database_name
                .as_deref()
                .and_then(|s| clean_opt(Some(s)))
            {
                guard.current_database = Some(fdb.to_string());
            }
            guard.current_schema = data
                .final_schema_name
                .as_deref()
                .and_then(|s| clean_opt(Some(s)))
                .map(str::to_string)
                .or_else(|| Some(sc.to_string()));
        }
        Ok(())
    }

    fn resolve_v1_poll_url(&self, data: &V1QueryData) -> Result<String> {
        if let Some(raw) = data.get_result_url.as_deref().and_then(|s| clean_opt(Some(s))) {
            return validate_same_origin_path(&self.http, raw);
        }
        if let Some(qid) = data.query_id.as_deref().and_then(|s| clean_opt(Some(s))) {
            validate_handle(qid)?;
            return Ok(self.http.url(&format!("/monitoring/queries/{qid}")));
        }
        Err(MantaError::Driver(
            "Snowflake async v1 query missing getResultUrl and queryId".into(),
        ))
    }

    async fn submit_and_poll_v1(
        &self,
        request_id: &str,
        sql: &str,
    ) -> Result<(V1QueryData, Arc<AtomicBool>, AsyncCancelGuard)> {
        let (done_flag, mut guard) = self.arm_v1_cancel(request_id, sql);
        let mut env = match self.post_v1_query(request_id, sql).await {
            Ok(e) => e,
            Err(e) => {
                self.untrack(request_id, &done_flag);
                guard.finish();
                return Err(e);
            }
        };

        if is_v1_in_progress(&env) {
            let poll_url = match env
                .data
                .as_ref()
                .ok_or_else(|| MantaError::Driver("Snowflake v1 response missing data".into()))
                .and_then(|d| self.resolve_v1_poll_url(d))
            {
                Ok(u) => u,
                Err(e) => {
                    self.untrack(request_id, &done_flag);
                    guard.finish();
                    return Err(e);
                }
            };

            let req_id_clone = request_id.to_string();
            let df_clone = done_flag.clone();
            env = self
                .poller
                .poll(guard, move || {
                    let poll_url = poll_url.clone();
                    let req_id_inner = req_id_clone.clone();
                    let df_inner = df_clone.clone();
                    async move {
                        let polled = match self.poll_v1_result(&poll_url).await {
                            Ok(p) => p,
                            Err(e) => {
                                self.untrack(&req_id_inner, &df_inner);
                                return Err(e);
                            }
                        };
                        if is_v1_in_progress(&polled) {
                            Ok(PollOutcome::Pending)
                        } else {
                            Ok(PollOutcome::Complete(polled))
                        }
                    }
                })
                .await?;

            // Re-arm cancel guard during S3 chunk downloads.
            guard = make_v1_cancel_guard(
                self.http.clone(),
                self.session.clone(),
                request_id.to_string(),
                sql.to_string(),
                done_flag.clone(),
                self.active_queries.clone(),
                self.cancels_fired.clone(),
            );
        }

        let data = match env.data {
            Some(d) => d,
            None => {
                self.untrack(request_id, &done_flag);
                guard.finish();
                return Err(MantaError::Driver(
                    "Snowflake v1 response missing `data`".into(),
                ));
            }
        };

        Ok((data, done_flag, guard))
    }
}

fn make_v1_cancel_guard(
    http: Arc<MantaHttpClient>,
    session: Arc<tokio::sync::Mutex<V1SessionState>>,
    request_id: String,
    sql_text: String,
    done_flag: Arc<AtomicBool>,
    active_queries: Arc<Mutex<HashMap<String, ActiveV1Query>>>,
    cancels_fired: Arc<AtomicU64>,
) -> AsyncCancelGuard {
    AsyncCancelGuard::new(move || async move {
        active_queries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&request_id);
        if !done_flag.swap(true, Ordering::SeqCst) {
            send_v1_abort(&http, &session, &request_id, &sql_text, &cancels_fired).await;
        }
    })
}

async fn send_v1_abort(
    http: &MantaHttpClient,
    session: &tokio::sync::Mutex<V1SessionState>,
    request_id: &str,
    sql_text: &str,
    cancels_fired: &AtomicU64,
) {
    cancels_fired.fetch_add(1, Ordering::SeqCst);
    let token = { session.lock().await.session_token.clone() };
    let Ok(auth_hdr) = snowflake_auth_header(&token) else {
        return;
    };
    let url = http.url("/queries/v1/abort-request");
    let req = http
        .client()
        .post(&url)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, CLIENT_USER_AGENT)
        .header("Authorization", auth_hdr)
        .json(&serde_json::json!({
            "sqlText": sql_text,
            "requestId": request_id,
        }));
    let _ = http.send_bounded(req, false).await;
}

#[async_trait]
impl SnowflakeTransport for SessionV1Transport {
    fn supports_cross_request_transactions(&self) -> bool {
        true
    }

    async fn execute_sql(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        limit: Option<usize>,
    ) -> Result<QueryResult> {
        self.ensure_v1_context(database, schema).await?;
        let start = Instant::now();
        let request_id = uuid::Uuid::new_v4().to_string();
        let (data, done_flag, mut guard) = self.submit_and_poll_v1(&request_id, sql).await?;
        self.update_session_context_from_data(&data).await;
        let col_meta = v1_columns(data.rowtype.as_deref());
        let rows_affected = v2_rows_affected(data.stats.as_ref());
        let mut rows = Vec::new();
        let mut truncated = false;

        if let Some(rowset) = data.rowset {
            append_rows(&col_meta, rowset, limit, &mut rows, &mut truncated);
        }

        if !truncated
            && let Some(chunks) = data.chunks.as_ref()
        {
            for chunk in chunks {
                let chunk_rows = match self
                    .download_s3_chunk(
                        &chunk.url,
                        data.chunk_headers.as_ref(),
                        data.qrmk.as_deref(),
                    )
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        self.untrack(&request_id, &done_flag);
                        guard.finish();
                        return Err(e);
                    }
                };
                append_rows(&col_meta, chunk_rows, limit, &mut rows, &mut truncated);
                if truncated {
                    break;
                }
            }
        }

        self.untrack(&request_id, &done_flag);
        guard.finish();

        Ok(QueryResult {
            columns: col_meta.into_iter().map(|c| c.info).collect(),
            rows,
            rows_affected,
            execution_time_ms: start.elapsed().as_millis() as u64,
            truncated,
            total_count: None,
            row_ids: Vec::new(),
        })
    }

    async fn stream_sql(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        sql: &str,
        batch: usize,
        tx: tokio::sync::mpsc::Sender<ReadBatch>,
    ) -> Result<u64> {
        self.ensure_v1_context(database, schema).await?;
        let batch = batch.max(1);
        let request_id = uuid::Uuid::new_v4().to_string();
        let (data, done_flag, mut guard) = self.submit_and_poll_v1(&request_id, sql).await?;
        self.update_session_context_from_data(&data).await;
        let col_meta = v1_columns(data.rowtype.as_deref());
        let col_infos: Vec<ColumnInfo> = col_meta.iter().map(|c| c.info.clone()).collect();
        if tx.send(ReadBatch::Columns(col_infos)).await.is_err() {
            if self.claim_cancel(&request_id, &done_flag) {
                send_v1_abort(
                    &self.http,
                    &self.session,
                    &request_id,
                    sql,
                    &self.cancels_fired,
                )
                .await;
            }
            guard.finish();
            return Ok(0);
        }

        let mut sent = 0u64;
        let mut pending = Vec::with_capacity(batch);
        if let Some(rowset) = data.rowset
            && !emit_stream_rows(&tx, &col_meta, rowset, batch, &mut pending, &mut sent).await
        {
            if self.claim_cancel(&request_id, &done_flag) {
                send_v1_abort(
                    &self.http,
                    &self.session,
                    &request_id,
                    sql,
                    &self.cancels_fired,
                )
                .await;
            }
            guard.finish();
            return Ok(sent);
        }

        if let Some(chunks) = data.chunks.as_ref() {
            for chunk in chunks {
                let chunk_rows = match self
                    .download_s3_chunk(
                        &chunk.url,
                        data.chunk_headers.as_ref(),
                        data.qrmk.as_deref(),
                    )
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        self.untrack(&request_id, &done_flag);
                        guard.finish();
                        return Err(e);
                    }
                };
                if !emit_stream_rows(&tx, &col_meta, chunk_rows, batch, &mut pending, &mut sent)
                    .await
                {
                    if self.claim_cancel(&request_id, &done_flag) {
                        send_v1_abort(
                            &self.http,
                            &self.session,
                            &request_id,
                            sql,
                            &self.cancels_fired,
                        )
                        .await;
                    }
                    guard.finish();
                    return Ok(sent);
                }
            }
        }

        if !pending.is_empty() {
            let n = pending.len() as u64;
            if tx.send(ReadBatch::Rows(pending)).await.is_ok() {
                sent += n;
            }
        }
        self.untrack(&request_id, &done_flag);
        guard.finish();
        Ok(sent)
    }

    async fn close(&self) -> Result<()> {
        let active: Vec<(String, ActiveV1Query)> = {
            self.active_queries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .collect()
        };
        for (req_id, entry) in active {
            if !entry.done_flag.swap(true, Ordering::SeqCst) {
                send_v1_abort(
                    &self.http,
                    &self.session,
                    &req_id,
                    &entry.sql_text,
                    &self.cancels_fired,
                )
                .await;
            }
        }
        Ok(())
    }
}

fn parse_browser_sso_secrets(secrets: &ResolvedSecrets) -> Result<V1SessionState> {
    let raw_access = clean_opt(secrets.oauth_access_token.as_deref());
    let raw_master = clean_opt(secrets.oauth_refresh_token.as_deref()).map(str::to_string);
    let expires_at = secrets.oauth_expires_at.unwrap_or(0);

    if let Some(tok) = raw_access {
        if tok.starts_with('{')
            && let Ok(parsed) = serde_json::from_str::<StoredSsoJson>(tok)
        {
            let sess = parsed
                .session_token
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_default();
            let master = parsed
                .master_token
                .filter(|s| !s.trim().is_empty())
                .or(raw_master);
            if sess.is_empty() && master.is_none() {
                return Err(MantaError::Auth(
                    "No Snowflake ExternalBrowser SSO session stored — open Manta to sign in"
                        .into(),
                ));
            }
            return Ok(V1SessionState {
                session_token: sess,
                master_token: master,
                session_expires_at: parsed.session_expires_at.unwrap_or(expires_at),
                sequence_id: 0,
                current_database: None,
                current_schema: None,
            });
        }
        return Ok(V1SessionState {
            session_token: tok.to_string(),
            master_token: raw_master,
            session_expires_at: expires_at,
            sequence_id: 0,
            current_database: None,
            current_schema: None,
        });
    }

    if let Some(master) = raw_master {
        return Ok(V1SessionState {
            session_token: String::new(),
            master_token: Some(master),
            session_expires_at: 0,
            sequence_id: 0,
            current_database: None,
            current_schema: None,
        });
    }

    Err(MantaError::Auth(
        "No Snowflake ExternalBrowser SSO session stored — open Manta to sign in".into(),
    ))
}

async fn login_v1_password(
    http: &MantaHttpClient,
    account_name: &str,
    username: &str,
    password: &str,
    query_params: &[(String, String)],
) -> Result<V1SessionState> {
    let url = if query_params.is_empty() {
        http.url("/session/v1/login-request")
    } else {
        let qs: Vec<String> = query_params
            .iter()
            .map(|(k, v)| format!("{}={}", percent_encode_query(k), percent_encode_query(v)))
            .collect();
        http.url(&format!("/session/v1/login-request?{}", qs.join("&")))
    };

    let req = http
        .client()
        .post(&url)
        .header(ACCEPT, "application/json")
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, CLIENT_USER_AGENT)
        .json(&serde_json::json!({
            "data": {
                "CLIENT_APP_ID": CLIENT_APP_ID,
                "CLIENT_APP_VERSION": env!("CARGO_PKG_VERSION"),
                "ACCOUNT_NAME": account_name,
                "LOGIN_NAME": username,
                "PASSWORD": password,
                "CLIENT_ENVIRONMENT": {
                    "APPLICATION": CLIENT_APP_ID,
                    "OS": std::env::consts::OS,
                },
                "SESSION_PARAMETERS": {
                    "JSON_RESULT_FORMAT": "json",
                    "BINARY_OUTPUT_FORMAT": "HEX",
                    "DATE_OUTPUT_FORMAT": "YYYY-MM-DD",
                    "TIME_OUTPUT_FORMAT": "HH24:MI:SS",
                    "TIMESTAMP_OUTPUT_FORMAT": "YYYY-MM-DD HH24:MI:SS.FF3 TZHTZM",
                    "TIMESTAMP_LTZ_OUTPUT_FORMAT": "YYYY-MM-DD HH24:MI:SS.FF3 TZHTZM",
                    "TIMESTAMP_NTZ_OUTPUT_FORMAT": "YYYY-MM-DD HH24:MI:SS.FF3",
                    "TIMESTAMP_TZ_OUTPUT_FORMAT": "YYYY-MM-DD HH24:MI:SS.FF3 TZHTZM",
                }
            }
        }));
    let resp = http.send_bounded(req, false).await?;
    if !resp.is_success() {
        return Err(v1_auth_error(&resp, "Snowflake password login failed"));
    }
    let env: V1Envelope<V1LoginData> = resp.json()?;
    if !env.success {
        return Err(v1_envelope_error(
            env.code.as_ref(),
            env.message.as_deref(),
            "Snowflake password login rejected",
            true,
        ));
    }
    let data = env.data.ok_or_else(|| {
        MantaError::Auth("Snowflake login-request response missing `data`".into())
    })?;
    let session_token = data
        .token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MantaError::Auth("Snowflake login response missing session token".into()))?;
    let master_token = data.master_token.filter(|s| !s.is_empty());
    let ttl = i64::try_from(data.validity_in_seconds.unwrap_or(DEFAULT_V1_SESSION_SECS))
        .unwrap_or(i64::MAX);
    let current_database = data
        .session_info
        .as_ref()
        .and_then(|si| clean_opt(si.database_name.as_deref()))
        .or_else(|| {
            query_params
                .iter()
                .find(|(k, _)| k == "databaseName")
                .map(|(_, v)| v.as_str())
        })
        .map(str::to_string);
    let current_schema = data
        .session_info
        .as_ref()
        .and_then(|si| clean_opt(si.schema_name.as_deref()))
        .or_else(|| {
            query_params
                .iter()
                .find(|(k, _)| k == "schemaName")
                .map(|(_, v)| v.as_str())
        })
        .map(str::to_string);

    Ok(V1SessionState {
        session_token,
        master_token,
        session_expires_at: now_unix_secs().saturating_add(ttl),
        sequence_id: 0,
        current_database,
        current_schema,
    })
}

fn snowflake_auth_header(token: &str) -> Result<HeaderValue> {
    if token.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'"') {
        return Err(MantaError::Auth(
            "Snowflake session token contains invalid HTTP header characters".into(),
        ));
    }
    HeaderValue::from_str(&format!("Snowflake Token=\"{token}\"")).map_err(|_| {
        MantaError::Auth("Snowflake session token cannot be encoded in Authorization header".into())
    })
}

fn v1_code_str(code: Option<&serde_json::Value>) -> Option<String> {
    code.and_then(|c| match c {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

fn is_v1_in_progress<T>(env: &V1Envelope<T>) -> bool {
    matches!(v1_code_str(env.code.as_ref()).as_deref(), Some("333334" | "333333"))
}

fn v1_columns(rowtype: Option<&[V1RowType]>) -> Vec<ColumnMeta> {
    rowtype
        .map(|cols| {
            cols.iter()
                .map(|c| ColumnMeta {
                    info: ColumnInfo {
                        name: c.name.clone(),
                        data_type: c.col_type.clone(),
                        nullable: c.nullable.unwrap_or(true),
                        ..Default::default()
                    },
                    scale: c.scale,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn v1_auth_error(resp: &HttpResponse, context: &str) -> MantaError {
    if let Ok(env) = resp.json::<V1Envelope<serde_json::Value>>() {
        return v1_envelope_error(env.code.as_ref(), env.message.as_deref(), context, true);
    }
    MantaError::Auth(format!("{context}: HTTP {}", resp.status.as_u16()))
}

fn v1_http_error(resp: &HttpResponse) -> MantaError {
    if let Ok(env) = resp.json::<V1Envelope<serde_json::Value>>() {
        return v1_envelope_error(
            env.code.as_ref(),
            env.message.as_deref(),
            "Snowflake error",
            false,
        );
    }
    let snippet = sanitize_snippet(&resp.text_lossy());
    MantaError::Driver(format!(
        "Snowflake HTTP {}: {}",
        resp.status.as_u16(),
        if snippet.is_empty() {
            "empty error response".to_string()
        } else {
            snippet
        }
    ))
}

fn v1_envelope_error(
    code: Option<&serde_json::Value>,
    message: Option<&str>,
    context: &str,
    force_auth: bool,
) -> MantaError {
    let code_s = v1_code_str(code);
    let msg_s = message
        .map(sanitize_snippet)
        .filter(|s| !s.is_empty());
    let full = match (code_s.as_deref(), msg_s.as_deref()) {
        (Some(c), Some(m)) => format!("{context} (code {c}): {m}"),
        (None, Some(m)) => format!("{context}: {m}"),
        (Some(c), None) => format!("{context} (code {c})"),
        (None, None) => context.to_string(),
    };
    if force_auth || matches!(code_s.as_deref(), Some("390112" | "390100" | "390144")) {
        MantaError::Auth(full)
    } else {
        MantaError::Driver(full)
    }
}

fn decode_maybe_gzip(raw: &[u8]) -> Result<Vec<u8>> {
    decode_maybe_gzip_with_limit(raw, MAX_HTTP_RESPONSE_BYTES)
}

fn decode_maybe_gzip_with_limit(raw: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    if raw.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(raw).take(max_bytes as u64 + 1);
        let mut out = Vec::new();
        decoder.read_to_end(&mut out).map_err(|e| {
            MantaError::Driver(format!("failed to gunzip Snowflake result chunk: {e}"))
        })?;
        if out.len() > max_bytes {
            return Err(MantaError::Driver(format!(
                "Snowflake uncompressed result chunk exceeded {max_bytes} byte safety limit"
            )));
        }
        Ok(out)
    } else {
        Ok(raw.to_vec())
    }
}

fn parse_v1_chunk_rows(bytes: &[u8]) -> Result<Vec<Vec<serde_json::Value>>> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| MantaError::Driver(format!("Snowflake chunk is not UTF-8: {e}")))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if let Ok(rows) = serde_json::from_str::<Vec<Vec<serde_json::Value>>>(trimmed) {
        return Ok(rows);
    }
    // Snowflake S3 JSON chunks can arrive as `[...],\n[...]` without outer `[` `]`.
    let wrapped = format!("[{}]", trimmed.trim_end_matches(','));
    serde_json::from_str::<Vec<Vec<serde_json::Value>>>(&wrapped)
        .map_err(|e| MantaError::Driver(format!("failed to decode Snowflake result chunk: {e}")))
}

// ============================================================================
// Validation & URL Safety Helpers
// ============================================================================

fn extract_snowflake_options(cfg: &ConnectionConfig) -> Result<ExtractedSnowflakeOptions> {
    match cfg.engine_options.as_ref() {
        Some(EngineOptions::Snowflake {
            account,
            warehouse,
            role,
            schema,
            auth_mode,
            oauth_client_id,
            oauth_redirect_port,
            oauth_scope,
        }) => Ok(ExtractedSnowflakeOptions {
            account: account.clone(),
            warehouse: warehouse.clone(),
            role: role.clone(),
            schema: schema.clone(),
            auth_mode: *auth_mode,
            oauth_client_id: oauth_client_id.clone(),
            oauth_redirect_port: *oauth_redirect_port,
            oauth_scope: oauth_scope.clone(),
        }),
        Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::Redshift { .. }
            | EngineOptions::TrinoPresto { .. }
            | EngineOptions::Druid { .. }
            | EngineOptions::Pinot { .. }
            | EngineOptions::BigQuery { .. }
            | EngineOptions::Databricks { .. }
            | EngineOptions::Athena { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        ) => Err(MantaError::Connection(
            "SnowflakeDriver requires Snowflake engine options".into(),
        )),
        None => Err(MantaError::Connection(
            "Snowflake connection requires `account` in EngineOptions::Snowflake".into(),
        )),
    }
}

fn resolve_endpoint(
    cfg: &ConnectionConfig,
    account: &str,
    base_url_override: Option<&str>,
) -> Result<ResolvedEndpoint> {
    let trimmed_acct = account.trim();
    if trimmed_acct.is_empty() {
        return Err(MantaError::Auth(
            "Snowflake account identifier cannot be empty".into(),
        ));
    }
    if trimmed_acct.starts_with('.')
        || trimmed_acct.ends_with('.')
        || trimmed_acct.contains("..")
        || !trimmed_acct
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(MantaError::Auth(
            "Snowflake account identifier contains invalid characters".into(),
        ));
    }

    let account_name = trimmed_acct
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed_acct)
        .to_string();

    let lower = trimmed_acct.to_ascii_lowercase();
    let account_host = if lower.ends_with(".snowflakecomputing.com")
        || lower.ends_with(".snowflakecomputing.cn")
        || lower.ends_with(".snowflakecomputing.global")
    {
        trimmed_acct.to_string()
    } else {
        format!("{trimmed_acct}.snowflakecomputing.com")
    };

    if let Some(ovr) = base_url_override.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = Url::parse(ovr)
            .map_err(|e| MantaError::Connection(format!("invalid Snowflake base URL: {e}")))?;
        let tls_enabled = match parsed.scheme() {
            "https" => true,
            "http" => {
                let h = parsed.host_str().unwrap_or("");
                if !is_loopback_host(h) {
                    return Err(MantaError::Connection(
                        "non-HTTPS base URL override is restricted to loopback hosts".into(),
                    ));
                }
                false
            }
            _ => {
                return Err(MantaError::Connection(
                    "Snowflake base URL override must use http or https".into(),
                ));
            }
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(MantaError::Connection(
                "Snowflake base URL override cannot contain embedded credentials".into(),
            ));
        }
        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| MantaError::Connection("Snowflake base URL override missing host".into()))?
            .to_string();
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if tls_enabled { 443 } else { 80 });
        return Ok(ResolvedEndpoint {
            account_name,
            account_host,
            remote_host: host,
            remote_port: port,
            tls_enabled,
        });
    }

    let host_override = clean_opt(cfg.host.as_deref());
    let (remote_host, remote_port) = if let Some(host_ovr) = host_override {
        validate_host_override(host_ovr)?;
        (host_ovr.to_string(), cfg.port.unwrap_or(443))
    } else {
        (account_host.clone(), cfg.port.unwrap_or(443))
    };

    Ok(ResolvedEndpoint {
        account_name,
        account_host,
        remote_host,
        remote_port,
        tls_enabled: cfg.tls.enabled || host_override.is_none(),
    })
}

fn validate_host_override(host: &str) -> Result<()> {
    if host.is_empty()
        || host
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace() || matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#'))
    {
        return Err(MantaError::Connection(
            "Snowflake host override contains invalid characters".into(),
        ));
    }
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if host.contains(':') && unbracketed.parse::<IpAddr>().is_err() {
        return Err(MantaError::Connection(
            "Snowflake host override cannot contain a port or scheme".into(),
        ));
    }
    Ok(())
}

fn validate_handle(handle: &str) -> Result<()> {
    if handle.is_empty()
        || handle != handle.trim()
        || !handle
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(MantaError::Driver(
            "Snowflake statement/query handle contains invalid characters".into(),
        ));
    }
    Ok(())
}

fn validate_same_origin_path(http: &MantaHttpClient, raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return Err(MantaError::Driver(
            "rejected malformed poll URL from Snowflake".into(),
        ));
    }
    if trimmed.starts_with('/') {
        if trimmed.starts_with("//") {
            return Err(MantaError::Driver(
                "rejected protocol-relative poll URL from Snowflake".into(),
            ));
        }
        return Ok(http.url(trimmed));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| MantaError::Driver(format!("invalid Snowflake poll URL: {e}")))?;
    let base = Url::parse(http.base_url())
        .map_err(|e| MantaError::Connection(format!("invalid Snowflake base URL: {e}")))?;
    if parsed.scheme() != base.scheme()
        || parsed.host_str() != base.host_str()
        || parsed.port_or_known_default() != base.port_or_known_default()
    {
        return Err(MantaError::Driver(
            "rejected cross-origin poll URL from Snowflake".into(),
        ));
    }
    let mut path = parsed.path().to_string();
    if let Some(q) = parsed.query() {
        path.push('?');
        path.push_str(q);
    }
    Ok(http.url(&path))
}

fn validate_s3_chunk_url(url: &str, base_url: &str) -> Result<()> {
    if url.is_empty()
        || url != url.trim()
        || url
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return Err(MantaError::Driver(
            "Snowflake result chunk URL contains invalid characters".into(),
        ));
    }
    let parsed = Url::parse(url)
        .map_err(|e| MantaError::Driver(format!("invalid Snowflake result chunk URL: {e}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.fragment().is_some()
    {
        return Err(MantaError::Driver(
            "rejected Snowflake result chunk URL with userinfo or fragment".into(),
        ));
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| MantaError::Driver("Snowflake result chunk URL missing host".into()))?;
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    let base = Url::parse(base_url)
        .map_err(|e| MantaError::Connection(format!("invalid Snowflake base URL: {e}")))?;
    let base_is_loopback = base.host_str().is_some_and(is_loopback_host);

    match parsed.scheme() {
        "http" if base_is_loopback && is_loopback_host(&host_lower) => Ok(()),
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
                    "rejected Snowflake result chunk URL targeting IP or loopback host".into(),
                ));
            }
            if !is_recognized_snowflake_stage_host(&host_lower) {
                return Err(MantaError::Driver(
                    "rejected Snowflake result chunk URL with unrecognized stage host".into(),
                ));
            }
            Ok(())
        }
        _ => Err(MantaError::Driver(
            "Snowflake result chunk URL must use https:// on a recognized stage host (or loopback http:// when using a loopback base URL)"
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

fn is_recognized_snowflake_stage_host(host: &str) -> bool {
    host == "storage.googleapis.com"
        || has_dns_suffix(host, ".storage.googleapis.com")
        || has_dns_suffix(host, ".amazonaws.com")
        || has_dns_suffix(host, ".amazonaws.com.cn")
        || has_dns_suffix(host, ".blob.core.windows.net")
        || has_dns_suffix(host, ".blob.core.chinacloudapi.cn")
        || has_dns_suffix(host, ".blob.core.usgovcloudapi.net")
}

fn is_loopback_host(host: &str) -> bool {
    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        ip.is_loopback()
    } else {
        host.eq_ignore_ascii_case("localhost")
    }
}

fn validate_token_header_value(label: &str, token: &str) -> Result<()> {
    if token.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MantaError::Auth(format!(
            "Snowflake {label} contains invalid control characters"
        )));
    }
    HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
        MantaError::Auth(format!(
            "Snowflake {label} cannot be encoded in Authorization header"
        ))
    })?;
    Ok(())
}

// ============================================================================
// Cell Value Decoding & SQL Helpers
// ============================================================================

fn append_rows(
    col_meta: &[ColumnMeta],
    raw_rows: Vec<Vec<serde_json::Value>>,
    limit: Option<usize>,
    out: &mut Vec<Vec<Value>>,
    truncated: &mut bool,
) {
    for raw_row in raw_rows {
        if limit.is_some_and(|l| out.len() >= l) {
            *truncated = true;
            break;
        }
        out.push(decode_row(col_meta, raw_row));
    }
}

async fn emit_stream_rows(
    tx: &tokio::sync::mpsc::Sender<ReadBatch>,
    col_meta: &[ColumnMeta],
    raw_rows: Vec<Vec<serde_json::Value>>,
    batch: usize,
    pending: &mut Vec<Vec<Value>>,
    sent: &mut u64,
) -> bool {
    for raw_row in raw_rows {
        pending.push(decode_row(col_meta, raw_row));
        if pending.len() >= batch {
            let chunk = std::mem::replace(pending, Vec::with_capacity(batch));
            let n = chunk.len() as u64;
            if tx.send(ReadBatch::Rows(chunk)).await.is_err() {
                return false;
            }
            *sent += n;
        }
    }
    true
}

fn decode_row(col_meta: &[ColumnMeta], raw_row: Vec<serde_json::Value>) -> Vec<Value> {
    raw_row
        .into_iter()
        .enumerate()
        .map(|(i, cell)| {
            let meta = col_meta.get(i);
            let ty = meta.map(|m| m.info.data_type.as_str()).unwrap_or("");
            let scale = meta.and_then(|m| m.scale);
            decode_snowflake_value(cell, ty, scale)
        })
        .collect()
}

fn decode_snowflake_value(
    cell: serde_json::Value,
    sf_type: &str,
    scale: Option<i64>,
) -> Value {
    if matches!(cell, serde_json::Value::Null) {
        return Value::Null;
    }

    let base_type = sf_type
        .split('(')
        .next()
        .unwrap_or(sf_type)
        .trim()
        .to_ascii_lowercase();

    match base_type.as_str() {
        "fixed" | "number" | "decimal" | "numeric" | "int" | "integer" | "bigint" | "smallint"
        | "tinyint" | "byteint" => {
            if scale.unwrap_or(0) > 0 {
                match cell {
                    serde_json::Value::String(s) => Value::Text(s),
                    serde_json::Value::Number(n) => Value::Text(n.to_string()),
                    other => json_fallback_text(other),
                }
            } else {
                match cell {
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
                    other => json_fallback_text(other),
                }
            }
        }
        "real" | "float" | "float4" | "float8" | "double" | "double precision" => match cell {
            serde_json::Value::Number(n) => n
                .as_f64()
                .map(Value::Float)
                .unwrap_or_else(|| Value::Text(n.to_string())),
            serde_json::Value::String(s) => parse_float_str(&s)
                .map(Value::Float)
                .unwrap_or(Value::Text(s)),
            other => json_fallback_text(other),
        },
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
            other => json_fallback_text(other),
        },
        "binary" | "varbinary" => match cell {
            serde_json::Value::String(s) => decode_hex_bytes(s.trim())
                .map(Value::Bytes)
                .unwrap_or(Value::Text(s)),
            other => json_fallback_text(other),
        },
        "variant" | "object" | "array" | "json" => match cell {
            other @ (serde_json::Value::Array(_) | serde_json::Value::Object(_)) => {
                Value::Json(other)
            }
            serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(&s)
                .map(Value::Json)
                .unwrap_or(Value::Text(s)),
            other => Value::Json(other),
        },
        "date" => match cell {
            serde_json::Value::Number(n) => n
                .as_i64()
                .and_then(format_epoch_days)
                .map(Value::Text)
                .unwrap_or_else(|| Value::Text(n.to_string())),
            serde_json::Value::String(s) => s
                .trim()
                .parse::<i64>()
                .ok()
                .and_then(format_epoch_days)
                .map(Value::Text)
                .unwrap_or(Value::Text(s)),
            other => json_fallback_text(other),
        },
        "time" => match cell {
            serde_json::Value::Number(n) => format_epoch_time_of_day(&n.to_string())
                .map(Value::Text)
                .unwrap_or_else(|| Value::Text(n.to_string())),
            serde_json::Value::String(s) => format_epoch_time_of_day(s.trim())
                .map(Value::Text)
                .unwrap_or(Value::Text(s)),
            other => json_fallback_text(other),
        },
        "timestamp" | "timestamp_ntz" | "timestamp_ltz" => match cell {
            serde_json::Value::Number(n) => format_epoch_timestamp(&n.to_string())
                .map(Value::Text)
                .unwrap_or_else(|| Value::Text(n.to_string())),
            serde_json::Value::String(s) => format_epoch_timestamp(s.trim())
                .map(Value::Text)
                .unwrap_or(Value::Text(s)),
            other => json_fallback_text(other),
        },
        "timestamp_tz" => match cell {
            serde_json::Value::String(s) => format_epoch_timestamp_tz(s.trim())
                .map(Value::Text)
                .unwrap_or(Value::Text(s)),
            other => json_fallback_text(other),
        },
        _ => json_fallback_text(cell),
    }
}

fn days_to_ymd(days_since_epoch: i64) -> Option<(i64, u32, u32)> {
    let z = days_since_epoch.checked_add(719_468)?;
    let era = if z >= 0 { z } else { z.checked_sub(146_096)? } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    Some((y, m as u32, d as u32))
}

fn format_ymd(y: i64, m: u32, d: u32) -> String {
    if y < 0 {
        format!("-{:04}-{m:02}-{d:02}", y.unsigned_abs())
    } else {
        format!("{y:04}-{m:02}-{d:02}")
    }
}

fn format_epoch_days(days: i64) -> Option<String> {
    let (y, m, d) = days_to_ymd(days)?;
    Some(format_ymd(y, m, d))
}

fn parse_epoch_decimal(raw: &str) -> Option<(i64, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (int_str, frac_str) = match trimmed.split_once('.') {
        Some((i, f)) => {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (i, f)
        }
        None => (trimmed, ""),
    };
    let is_neg = int_str.starts_with('-');
    let mut whole = int_str.parse::<i64>().ok()?;
    let mut frac = frac_str.trim_end_matches('0').to_string();
    if is_neg && !frac.is_empty() {
        // Borrow 1 second so fractional seconds move forward from floor(epoch).
        whole = whole.checked_sub(1)?;
        let digits: Vec<u8> = frac.bytes().map(|b| b - b'0').collect();
        let mut complement = Vec::with_capacity(digits.len());
        let mut borrow = 0u8;
        let mut carry = 1u8;
        for &d in digits.iter().rev() {
            let sub = 10u8 - borrow;
            let val = if carry > 0 {
                carry = 0;
                if d == 0 {
                    borrow = 0;
                    0
                } else {
                    borrow = 1;
                    sub - d
                }
            } else {
                9 - d
            };
            complement.push(b'0' + val);
        }
        complement.reverse();
        frac = String::from_utf8(complement).ok()?.trim_end_matches('0').to_string();
    }
    Some((whole, frac))
}

fn format_epoch_time_of_day(raw: &str) -> Option<String> {
    if raw.contains(':') {
        return None;
    }
    let (secs, frac) = parse_epoch_decimal(raw)?;
    if !(0..86_400).contains(&secs) {
        return None;
    }
    let hh = secs / 3_600;
    let mm = (secs % 3_600) / 60;
    let ss = secs % 60;
    if frac.is_empty() {
        Some(format!("{hh:02}:{mm:02}:{ss:02}"))
    } else {
        Some(format!("{hh:02}:{mm:02}:{ss:02}.{frac}"))
    }
}

fn format_utc_secs_with_frac(secs: i64, frac: &str) -> Option<String> {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = days_to_ymd(days)?;
    let hh = rem / 3_600;
    let mm = (rem % 3_600) / 60;
    let ss = rem % 60;
    let date = format_ymd(y, m, d);
    if frac.is_empty() {
        Some(format!("{date} {hh:02}:{mm:02}:{ss:02}"))
    } else {
        Some(format!("{date} {hh:02}:{mm:02}:{ss:02}.{frac}"))
    }
}

fn format_epoch_timestamp(raw: &str) -> Option<String> {
    let (secs, frac) = parse_epoch_decimal(raw)?;
    format_utc_secs_with_frac(secs, &frac)
}

fn format_epoch_timestamp_tz(raw: &str) -> Option<String> {
    let mut parts = raw.split_whitespace();
    let ts_part = parts.next()?;
    let off_part = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let (utc_secs, frac) = parse_epoch_decimal(ts_part)?;
    let raw_off = off_part.parse::<i64>().ok()?;
    if !(0..=2_880).contains(&raw_off) {
        return None;
    }
    let offset_mins = raw_off - 1_440;
    let local_secs = utc_secs.checked_add(offset_mins.checked_mul(60)?)?;
    let base = format_utc_secs_with_frac(local_secs, &frac)?;
    let sign = if offset_mins >= 0 { '+' } else { '-' };
    let abs_mins = offset_mins.abs();
    let oh = abs_mins / 60;
    let om = abs_mins % 60;
    Some(format!("{base}{sign}{oh:02}:{om:02}"))
}

fn json_fallback_text(cell: serde_json::Value) -> Value {
    match cell {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::String(s) => Value::Text(s),
        serde_json::Value::Bool(b) => Value::Bool(b),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(Value::Int)
            .or_else(|| n.as_f64().map(Value::Float))
            .unwrap_or_else(|| Value::Text(n.to_string())),
        other @ (serde_json::Value::Array(_) | serde_json::Value::Object(_)) => Value::Json(other),
    }
}

fn parse_float_str(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("nan") {
        Some(f64::NAN)
    } else if trimmed.eq_ignore_ascii_case("infinity") || trimmed.eq_ignore_ascii_case("inf") {
        Some(f64::INFINITY)
    } else if trimmed.eq_ignore_ascii_case("-infinity") || trimmed.eq_ignore_ascii_case("-inf") {
        Some(f64::NEG_INFINITY)
    } else {
        trimmed.parse::<f64>().ok()
    }
}

fn decode_hex_bytes(hex: &str) -> Option<Vec<u8>> {
    let clean = hex.strip_prefix("0x").or_else(|| hex.strip_prefix("0X")).unwrap_or(hex);
    let (pairs, rem) = clean.as_bytes().as_chunks::<2>();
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

fn quote_snowflake_literal(s: &str) -> String {
    let sanitized = s.replace('\0', "");
    format!("'{}'", sanitized.replace('\'', "''"))
}

fn value_to_snowflake_literal(v: &Value) -> Result<String> {
    use std::fmt::Write;
    match v {
        Value::Null => Ok("NULL".into()),
        Value::Bool(b) => Ok(if *b { "TRUE" } else { "FALSE" }.into()),
        Value::Int(i) => Ok(i.to_string()),
        Value::Float(f) => Ok(if f.is_finite() {
            f.to_string()
        } else {
            "NULL".into()
        }),
        Value::Text(s) => {
            if s.contains('\0') {
                return Err(MantaError::QueryRejected(
                    "Snowflake SQL string literal cannot contain NUL bytes".into(),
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
                    "Snowflake JSON literal cannot contain NUL bytes".into(),
                ));
            }
            Ok(format!("'{}'", s.replace('\'', "''")))
        }
    }
}

fn quote_snowflake_target(db: Option<&str>, schema: Option<&str>, table: &str) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some(d) = clean_opt(db) {
        parts.push(quote_ident(EngineKind::Snowflake, d));
    }
    if let Some(s) = clean_opt(schema) {
        parts.push(quote_ident(EngineKind::Snowflake, s));
    }
    parts.push(quote_ident(EngineKind::Snowflake, table.trim()));
    parts.join(".")
}

fn build_snowflake_select_sql(
    db: Option<&str>,
    schema: Option<&str>,
    table: &str,
    filter: Option<&str>,
    sort: &[SortSpec],
) -> String {
    let target = quote_snowflake_target(db, schema, table);
    let mut sql = format!("SELECT * FROM {target}");
    if let Some(f) = filter.map(str::trim).filter(|s| !s.is_empty()) {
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
                format!("{} {dir}", quote_ident(EngineKind::Snowflake, &s.column))
            })
            .collect();
        sql.push_str(" ORDER BY ");
        sql.push_str(&clauses.join(", "));
    }
    sql
}

fn build_snowflake_page_sql(
    db: Option<&str>,
    schema: Option<&str>,
    table: &str,
    req: &PageRequest,
) -> (String, String) {
    let select = build_snowflake_select_sql(db, schema, table, req.filter.as_deref(), &req.sort);
    let page = format!("{select} LIMIT {} OFFSET {}", req.limit, req.offset);
    let target = quote_snowflake_target(db, schema, table);
    let mut count = format!("SELECT COUNT(*) FROM {target}");
    if let Some(f) = req.filter.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        count.push_str(" WHERE (");
        count.push_str(f);
        count.push(')');
    }
    (page, count)
}

fn build_snowflake_batch_insert_sql(
    db: Option<&str>,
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
    let target = quote_snowflake_target(db, schema, table);
    let cols: Vec<String> = columns
        .iter()
        .map(|c| quote_ident(EngineKind::Snowflake, c))
        .collect();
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
            sql.push_str(&value_to_snowflake_literal(val)?);
        }
        sql.push(')');
    }
    Ok(sql)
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

fn clean_opt(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

fn now_unix_secs() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(0)
}

fn percent_encode_query(s: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use manta_core::connection::{
        ConnectionConfig, EngineKind, EngineOptions, EnvTag, ResolvedSecrets, SnowflakeAuthMode,
    };
    use manta_core::driver::{
        DriverRegistry, ImportBatchMsg, ImportedRow, OAuthTokenSet, PageRequest, ReadBatch,
        ReadSource, RowErrorPolicy, RowImportPlan, SortDirection, SortSpec, SqlChunk, SqlStreamMsg,
        Value,
    };
    use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaKeyPair, UnparsedPublicKey};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::cloud_auth::rsa_spki_sha256_fingerprint;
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
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        delay: Duration,
    }

    impl MockHttpReply {
        fn json(status: &'static str, val: serde_json::Value) -> Self {
            Self {
                status,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: val.to_string().into_bytes(),
                delay: Duration::ZERO,
            }
        }

        fn bytes(status: &'static str, body: Vec<u8>) -> Self {
            Self {
                status,
                headers: vec![("Content-Type".into(), "application/octet-stream".into())],
                body,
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
        let mut content_len = 0usize;
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                let lower = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                if lower == "content-length" {
                    content_len = val.parse().unwrap_or(0);
                }
                headers.insert(lower, val);
            }
        }
        while buf.len() < header_end + content_len {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let body = String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_len)])
            .into_owned();
        Some(RecordedRequest {
            method,
            target,
            headers,
            body,
        })
    }

    async fn spawn_mock_http<F>(
        handler: F,
    ) -> (
        u16,
        Arc<Mutex<Vec<RecordedRequest>>>,
        tokio::task::JoinHandle<()>,
    )
    where
        F: Fn(&RecordedRequest, usize) -> MockHttpReply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let rec_srv = recorded.clone();
        let handler = Arc::new(handler);

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let rec = rec_srv.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    if let Some(req) = read_http_request(&mut sock).await {
                        let idx = {
                            let mut guard = rec.lock().unwrap();
                            let i = guard.len();
                            guard.push(req.clone());
                            i
                        };
                        let reply = handler(&req, idx);
                        if !reply.delay.is_zero() {
                            tokio::time::sleep(reply.delay).await;
                        }
                        let mut head = format!(
                            "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                            reply.status,
                            reply.body.len()
                        );
                        for (k, v) in reply.headers {
                            head.push_str(&format!("{k}: {v}\r\n"));
                        }
                        head.push_str("\r\n");
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(&reply.body).await;
                    }
                });
            }
        });
        (port, recorded, task)
    }

    fn base64url_decode_test(input: &str) -> Vec<u8> {
        let mut val = 0u32;
        let mut valb = -8i32;
        let mut out = Vec::new();
        for &b in input.as_bytes() {
            let d = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'-' => 62,
                b'_' => 63,
                _ => panic!("unexpected base64url byte {b}"),
            };
            val = (val << 6) | u32::from(d);
            valb += 6;
            if valb >= 0 {
                out.push(((val >> valb) & 0xff) as u8);
                valb -= 8;
            }
        }
        out
    }

    fn verify_rs256_jwt(token: &str, pem: &str) -> serde_json::Value {
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3, "expected 3 JWT segments");
        let mut reader = pem.as_bytes();
        let pkcs8 = match rustls_pemfile::read_one(&mut reader).unwrap().unwrap() {
            rustls_pemfile::Item::Pkcs8Key(der) => der,
            other => panic!("unexpected PEM item: {other:?}"),
        };
        let kp = RsaKeyPair::from_pkcs8(pkcs8.secret_pkcs8_der()).unwrap();
        let pub_key = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, kp.public().as_ref());
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let sig = base64url_decode_test(parts[2]);
        pub_key
            .verify(signing_input.as_bytes(), &sig)
            .expect("JWT RS256 signature must verify");
        serde_json::from_slice(&base64url_decode_test(parts[1])).unwrap()
    }

    fn test_ssh() -> Arc<SshTunnelManager> {
        Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-snowflake-test-kh"),
        ))
    }

    fn snowflake_cfg(port: u16, account: &str, auth_mode: SnowflakeAuthMode) -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("sf-test", EngineKind::Snowflake, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        cfg.port = Some(port);
        cfg.tls.enabled = false;
        cfg.username = Some("alice".into());
        cfg.default_database = Some("ANALYTICS".into());
        cfg.engine_options = Some(EngineOptions::Snowflake {
            account: account.into(),
            warehouse: Some("COMPUTE_WH".into()),
            role: Some("ANALYST".into()),
            schema: Some("PUBLIC".into()),
            auth_mode,
            oauth_client_id: None,
            oauth_redirect_port: None,
            oauth_scope: None,
        });
        cfg
    }

    #[tokio::test]
    async fn snowflake_v2_transport_handles_keypair_jwt_async_poll_partitions_and_cancel_on_drop() {
        let ping_done = Arc::new(AtomicBool::new(false));
        let poll_count = Arc::new(AtomicUsize::new(0));
        let cancel_seen = Arc::new(AtomicBool::new(false));

        let ping_srv = ping_done.clone();
        let poll_srv = poll_count.clone();
        let cancel_srv = cancel_seen.clone();

        let (port, recorded, srv) = spawn_mock_http(move |req, _| {
            assert_eq!(
                req.header("x-snowflake-authorization-token-type"),
                Some("KEYPAIR_JWT")
            );
            let auth = req.header("authorization").unwrap();
            let jwt = auth.strip_prefix("Bearer ").unwrap();
            let claims = verify_rs256_jwt(jwt, TEST_RSA_PKCS8_PEM);
            let expected_fp = rsa_spki_sha256_fingerprint(TEST_RSA_PKCS8_PEM).unwrap();
            assert_eq!(claims["iss"], format!("XY12345.ALICE.{expected_fp}"));
            assert_eq!(claims["sub"], "XY12345.ALICE");
            assert!(claims["exp"].as_i64().unwrap() > claims["iat"].as_i64().unwrap());

            if req.method == "POST" && req.target == "/api/v2/statements" {
                let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let sql = body["statement"].as_str().unwrap();
                if sql == "SELECT 1" && !ping_srv.swap(true, Ordering::SeqCst) {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "resultSetMetaData": {
                                "numRows": 1,
                                "rowType": [{"name": "1", "type": "fixed", "scale": 0, "nullable": false}]
                            },
                            "data": [["1"]],
                            "code": "090001",
                            "statementHandle": "h-ping"
                        }),
                    );
                }
                if sql.contains("SLOW_CANCEL") {
                    return MockHttpReply::json(
                        "202 Accepted",
                        serde_json::json!({
                            "code": "333334",
                            "message": "Asynchronous execution in progress.",
                            "statementHandle": "h-cancel-me",
                            "statementStatusUrl": "/api/v2/statements/h-cancel-me"
                        }),
                    );
                }
                return MockHttpReply::json(
                    "202 Accepted",
                    serde_json::json!({
                        "code": "333334",
                        "message": "Asynchronous execution in progress.",
                        "statementHandle": "h-async-1",
                        "statementStatusUrl": "/api/v2/statements/h-async-1"
                    }),
                );
            }

            if req.method == "GET" && req.target == "/api/v2/statements/h-async-1" {
                let n = poll_srv.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return MockHttpReply::json(
                        "202 Accepted",
                        serde_json::json!({
                            "code": "333334",
                            "statementHandle": "h-async-1"
                        }),
                    );
                }
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {
                            "numRows": 2,
                            "partitionInfo": [
                                {"rowCount": 1, "uncompressedSize": 128},
                                {"rowCount": 1, "uncompressedSize": 128}
                            ],
                            "rowType": [
                                {"name": "ID", "type": "fixed", "scale": 0, "nullable": false},
                                {"name": "PRICE", "type": "fixed", "scale": 2, "nullable": true},
                                {"name": "RATIO", "type": "real", "nullable": true},
                                {"name": "ACTIVE", "type": "boolean", "nullable": false},
                                {"name": "META", "type": "variant", "nullable": true},
                                {"name": "RAW_BIN", "type": "binary", "nullable": true},
                                {"name": "CREATED_AT", "type": "timestamp_ntz", "nullable": true}
                            ]
                        },
                        "data": [
                            ["42", "19.95", "1.5", "true", "{\"k\":\"v\"}", "48656C6C6F", "2026-12-17 10:00:00.000"]
                        ],
                        "code": "090001",
                        "statementHandle": "h-async-1"
                    }),
                );
            }

            if req.method == "GET" && req.target == "/api/v2/statements/h-async-1?partition=1" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "data": [
                            ["99", "0.50", "NaN", "false", "[1,2]", "CAFE", null]
                        ],
                        "code": "090001",
                        "statementHandle": "h-async-1"
                    }),
                );
            }

            if req.method == "GET" && req.target == "/api/v2/statements/h-cancel-me" {
                return MockHttpReply::json(
                    "202 Accepted",
                    serde_json::json!({
                        "code": "333334",
                        "statementHandle": "h-cancel-me"
                    }),
                )
                .with_delay(Duration::from_millis(50));
            }

            if req.method == "POST" && req.target == "/api/v2/statements/h-cancel-me/cancel" {
                cancel_srv.store(true, Ordering::SeqCst);
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({"code": "090001", "message": "Statement cancelled."}),
                );
            }

            panic!("unexpected request: {} {}", req.method, req.target);
        })
        .await;

        let cfg = snowflake_cfg(port, "xy12345.us-east-1", SnowflakeAuthMode::KeyPair);
        let secrets = ResolvedSecrets {
            private_key_pem: Some(TEST_RSA_PKCS8_PEM.into()),
            ..Default::default()
        };

        let driver = SnowflakeDriver::connect(&cfg, &secrets, test_ssh(), None)
            .await
            .unwrap();
        assert_eq!(driver.engine(), EngineKind::Snowflake);
        assert!(driver.capabilities().supports_cancel);
        assert!(driver.capabilities().supports_schemas);
        assert!(!driver.capabilities().supports_inline_edit);

        let res = driver
            .execute_read("ANALYTICS", "SELECT * FROM ORDERS", None)
            .await
            .unwrap();
        assert_eq!(res.columns.len(), 7);
        assert_eq!(res.rows.len(), 2);
        assert_eq!(res.rows[0][0], Value::Int(42));
        assert_eq!(res.rows[0][1], Value::Text("19.95".into()));
        assert_eq!(res.rows[0][2], Value::Float(1.5));
        assert_eq!(res.rows[0][3], Value::Bool(true));
        assert_eq!(res.rows[0][4], Value::Json(serde_json::json!({"k": "v"})));
        assert_eq!(res.rows[0][5], Value::Bytes(b"Hello".to_vec()));
        assert_eq!(
            res.rows[0][6],
            Value::Text("2026-12-17 10:00:00.000".into())
        );

        assert_eq!(res.rows[1][0], Value::Int(99));
        assert_eq!(res.rows[1][1], Value::Text("0.50".into()));
        match res.rows[1][2] {
            Value::Float(f) => assert!(f.is_nan()),
            ref other => panic!("expected NaN Float, got {other:?}"),
        }
        assert_eq!(res.rows[1][3], Value::Bool(false));
        assert_eq!(res.rows[1][4], Value::Json(serde_json::json!([1, 2])));
        assert_eq!(res.rows[1][5], Value::Bytes(vec![0xca, 0xfe]));
        assert_eq!(res.rows[1][6], Value::Null);

        // Stream read across async poll + partitions.
        poll_count.store(0, Ordering::SeqCst);
        let (stx, mut srx) = tokio::sync::mpsc::channel(8);
        let streamed = driver
            .stream_read(
                "ANALYTICS",
                ReadSource::Object {
                    object: "PUBLIC.ORDERS".into(),
                    filter: None,
                    sort: vec![],
                },
                1,
                stx,
            )
            .await
            .unwrap();
        assert_eq!(streamed, 2);
        let mut batches = Vec::new();
        while let Some(b) = srx.recv().await {
            batches.push(b);
        }
        assert!(matches!(batches[0], ReadBatch::Columns(ref c) if c.len() == 7));
        assert!(matches!(batches[1], ReadBatch::Rows(ref r) if r.len() == 1));
        assert!(matches!(batches[2], ReadBatch::Rows(ref r) if r.len() == 1));

        // Cancel-on-drop test: drop an in-flight async poll future and assert POST /cancel fires.
        {
            let fut = driver.execute_read("ANALYTICS", "SELECT * FROM SLOW_CANCEL", None);
            tokio::pin!(fut);
            let _ = tokio::time::timeout(Duration::from_millis(25), &mut fut).await;
        }
        for _ in 0..40 {
            if cancel_seen.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(cancel_seen.load(Ordering::SeqCst), "expected POST /cancel on drop");
        assert!(driver.cancels_fired() >= 1);

        let _ = recorded;
        driver.close().await.unwrap();
        srv.abort();
    }

    #[tokio::test]
    async fn snowflake_v1_transport_handles_external_browser_session_s3_gzip_chunks_and_single_flight_renewal() {
        let s3_saw_auth = Arc::new(AtomicBool::new(false));
        let s3_saw_auth_srv = s3_saw_auth.clone();
        let (s3_port, _s3_rec, s3_srv) = spawn_mock_http(move |req, _| {
            if req.header("authorization").is_some() {
                s3_saw_auth_srv.store(true, Ordering::SeqCst);
            }
            assert_eq!(req.target, "/chunk-1.json.gz");
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(br#"["2","beta","{\"ok\":true}"]"#)
                .unwrap();
            let gz_bytes = enc.finish().unwrap();
            MockHttpReply::bytes("200 OK", gz_bytes)
        })
        .await;

        let renew_hits = Arc::new(AtomicUsize::new(0));
        let renew_hits_srv = renew_hits.clone();
        let hit_v2 = Arc::new(AtomicBool::new(false));
        let hit_v2_srv = hit_v2.clone();
        let abort_seen = Arc::new(AtomicBool::new(false));
        let abort_seen_srv = abort_seen.clone();

        let (sf_port, _sf_rec, sf_srv) = spawn_mock_http(move |req, _| {
            if req.target.starts_with("/api/v2/") {
                hit_v2_srv.store(true, Ordering::SeqCst);
                return MockHttpReply::json("500 Internal Server Error", serde_json::json!({}));
            }

            if req.method == "POST" && req.target == "/session/token-request" {
                assert_eq!(
                    req.header("authorization"),
                    Some(r#"Snowflake Token="master-tok-1""#)
                );
                let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                assert_eq!(body["requestType"], "RENEW");
                assert_eq!(body["oldSessionToken"], "sess-tok-expired");
                renew_hits_srv.fetch_add(1, Ordering::SeqCst);
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "data": {
                            "sessionToken": "sess-tok-fresh",
                            "validityInSecondsSS": 3600,
                            "masterToken": "master-tok-2",
                            "masterValidityInSeconds": 14400
                        }
                    }),
                )
                .with_delay(Duration::from_millis(25));
            }

            if req.method == "POST" && req.target.starts_with("/queries/v1/abort-request") {
                abort_seen_srv.store(true, Ordering::SeqCst);
                return MockHttpReply::json("200 OK", serde_json::json!({"success": true}));
            }

            if req.method == "POST" && req.target.starts_with("/queries/v1/query-request") {
                let auth = req.header("authorization").unwrap_or("");
                let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let sql = body["sqlText"].as_str().unwrap_or("");
                assert_eq!(body["parameters"]["JSON_RESULT_FORMAT"], "json");

                if sql == "SELECT 1" {
                    assert_eq!(auth, r#"Snowflake Token="sess-tok-expired""#);
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "success": true,
                            "data": {
                                "queryId": "q-ping",
                                "rowtype": [{"name": "1", "type": "fixed", "scale": 0}],
                                "rowset": [["1"]]
                            }
                        }),
                    );
                }

                if auth == r#"Snowflake Token="sess-tok-expired""# {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "success": false,
                            "code": "390112",
                            "message": "Session no longer exists. New login required to access the service."
                        }),
                    );
                }

                assert_eq!(auth, r#"Snowflake Token="sess-tok-fresh""#);

                if sql.contains("SLOW_ABORT") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "success": true,
                            "code": "333334",
                            "data": {
                                "queryId": "q-slow",
                                "getResultUrl": "/monitoring/queries/q-slow"
                            }
                        }),
                    );
                }

                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "data": {
                            "queryId": "q-chunks",
                            "rowtype": [
                                {"name": "ID", "type": "fixed", "scale": 0},
                                {"name": "LABEL", "type": "text"},
                                {"name": "PAYLOAD", "type": "variant"}
                            ],
                            "rowset": [["1", "alpha", "{\"ok\":false}"]],
                            "chunks": [
                                {"url": format!("http://127.0.0.1:{s3_port}/chunk-1.json.gz"), "rowCount": 1}
                            ],
                            "chunkHeaders": {
                                "x-amz-server-side-encryption-customer-algorithm": "AES256"
                            }
                        }
                    }),
                );
            }

            if req.method == "GET" && req.target == "/monitoring/queries/q-slow" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "code": "333334",
                        "data": {"queryId": "q-slow"}
                    }),
                )
                .with_delay(Duration::from_millis(50));
            }

            panic!("unexpected request: {} {}", req.method, req.target);
        })
        .await;

        let persisted: Arc<Mutex<Vec<OAuthTokenSet>>> = Arc::new(Mutex::new(Vec::new()));
        let persisted_cb = persisted.clone();
        let persist_fn: TokenPersistFn = Arc::new(move |tokens| {
            persisted_cb.lock().unwrap().push(tokens);
            Ok(())
        });

        let cfg = snowflake_cfg(sf_port, "xy12345", SnowflakeAuthMode::BrowserSso);
        let secrets = ResolvedSecrets {
            oauth_access_token: Some("sess-tok-expired".into()),
            oauth_refresh_token: Some("master-tok-1".into()),
            oauth_expires_at: None,
            ..Default::default()
        };

        let driver = Arc::new(
            SnowflakeDriver::connect(&cfg, &secrets, test_ssh(), Some(persist_fn))
                .await
                .unwrap(),
        );

        // Fire 4 concurrent queries that all hit 390112 and must trigger only ONE renewal.
        let mut handles = Vec::new();
        for _ in 0..4 {
            let d = driver.clone();
            handles.push(tokio::spawn(async move {
                d.execute_read("ANALYTICS", "SELECT ID, LABEL, PAYLOAD FROM T", None)
                    .await
            }));
        }
        for h in handles {
            let res = h.await.unwrap().unwrap();
            assert_eq!(res.rows.len(), 2);
            assert_eq!(res.rows[0][0], Value::Int(1));
            assert_eq!(res.rows[0][1], Value::Text("alpha".into()));
            assert_eq!(res.rows[0][2], Value::Json(serde_json::json!({"ok": false})));
            assert_eq!(res.rows[1][0], Value::Int(2));
            assert_eq!(res.rows[1][1], Value::Text("beta".into()));
            assert_eq!(res.rows[1][2], Value::Json(serde_json::json!({"ok": true})));
        }

        assert_eq!(renew_hits.load(Ordering::SeqCst), 1);
        assert!(
            !hit_v2.load(Ordering::SeqCst),
            "v1 transport must NEVER hit /api/v2/statements"
        );
        assert!(
            !s3_saw_auth.load(Ordering::SeqCst),
            "S3 chunk GET must NOT receive Snowflake Authorization header"
        );
        {
            let saved = persisted.lock().unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].access_token, "sess-tok-fresh");
            assert_eq!(saved[0].refresh_token.as_deref(), Some("master-tok-2"));
        }

        // Cancel-on-drop must call /queries/v1/abort-request.
        {
            let fut = driver.execute_read("ANALYTICS", "SELECT * FROM SLOW_ABORT", None);
            tokio::pin!(fut);
            let _ = tokio::time::timeout(Duration::from_millis(25), &mut fut).await;
        }
        for _ in 0..40 {
            if abort_seen.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(
            abort_seen.load(Ordering::SeqCst),
            "expected POST /queries/v1/abort-request on drop"
        );

        driver.close().await.unwrap();
        sf_srv.abort();
        s3_srv.abort();
    }

    #[tokio::test]
    async fn snowflake_supports_pat_oauth_pkce_refresh_and_password_auth() {
        // 1. PAT + introspection + pagination + script + import
        let (pat_port, pat_rec, pat_srv) = spawn_mock_http(|req, _| {
            assert_eq!(
                req.header("x-snowflake-authorization-token-type"),
                Some("PROGRAMMATIC_ACCESS_TOKEN")
            );
            assert_eq!(req.header("authorization"), Some("Bearer pat-secret-123"));
            let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
            let sql = body["statement"].as_str().unwrap();
            if sql == "SELECT 1" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [{"name": "1", "type": "fixed", "scale": 0}]},
                        "data": [["1"]]
                    }),
                );
            }
            if sql == "SHOW DATABASES" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [
                            {"name": "created_on", "type": "timestamp_ltz"},
                            {"name": "name", "type": "text"}
                        ]},
                        "data": [
                            ["2026-01-01", "ANALYTICS"],
                            ["2026-01-01", "RAW_DATA"]
                        ]
                    }),
                );
            }
            if sql.contains("INFORMATION_SCHEMA.TABLES") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [
                            {"name": "TABLE_SCHEMA", "type": "text"},
                            {"name": "TABLE_NAME", "type": "text"},
                            {"name": "TABLE_TYPE", "type": "text"}
                        ]},
                        "data": [
                            ["PUBLIC", "USERS", "BASE TABLE"],
                            ["PUBLIC", "USERS_V", "VIEW"]
                        ]
                    }),
                );
            }
            if sql.contains("INFORMATION_SCHEMA.COLUMNS") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [
                            {"name": "TABLE_SCHEMA", "type": "text"},
                            {"name": "TABLE_NAME", "type": "text"},
                            {"name": "COLUMN_NAME", "type": "text"},
                            {"name": "DATA_TYPE", "type": "text"},
                            {"name": "IS_NULLABLE", "type": "text"},
                            {"name": "COLUMN_DEFAULT", "type": "text"}
                        ]},
                        "data": [
                            ["PUBLIC", "USERS", "ID", "NUMBER", "NO", null],
                            ["PUBLIC", "USERS_V", "ID", "NUMBER", "YES", null]
                        ]
                    }),
                );
            }
            if sql.contains("INFORMATION_SCHEMA.VIEWS") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [{"name": "VIEW_DEFINITION", "type": "text"}]},
                        "data": [["SELECT ID FROM USERS"]]
                    }),
                );
            }
            if sql.contains("INFORMATION_SCHEMA.FUNCTIONS") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [
                            {"name": "FUNCTION_SCHEMA", "type": "text"},
                            {"name": "FUNCTION_NAME", "type": "text"},
                            {"name": "ARGUMENT_SIGNATURE", "type": "text"}
                        ]},
                        "data": [["PUBLIC", "ADD_ONE", "(X NUMBER)"]]
                    }),
                );
            }
            if sql.contains("INFORMATION_SCHEMA.PROCEDURES") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [
                            {"name": "PROCEDURE_SCHEMA", "type": "text"},
                            {"name": "PROCEDURE_NAME", "type": "text"},
                            {"name": "ARGUMENT_SIGNATURE", "type": "text"}
                        ]},
                        "data": []
                    }),
                );
            }
            if sql.starts_with("SELECT COUNT(*)") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [{"name": "COUNT(*)", "type": "fixed", "scale": 0}]},
                        "data": [["12"]]
                    }),
                );
            }
            if sql.contains("LIMIT 2 OFFSET 4") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [{"name": "ID", "type": "fixed", "scale": 0}]},
                        "data": [["5"], ["6"]]
                    }),
                );
            }
            MockHttpReply::json(
                "200 OK",
                serde_json::json!({
                    "resultSetMetaData": {"rowType": []},
                    "data": [],
                    "stats": {"numRowsInserted": 2}
                }),
            )
        })
        .await;

        let pat_cfg = snowflake_cfg(pat_port, "xy12345", SnowflakeAuthMode::Pat);
        let pat_secrets = ResolvedSecrets {
            access_token: Some("pat-secret-123".into()),
            ..Default::default()
        };
        let drv = SnowflakeDriver::connect(&pat_cfg, &pat_secrets, test_ssh(), None)
            .await
            .unwrap();
        let pat_dbg = format!("{drv:?}");
        assert!(!pat_dbg.contains("pat-secret-123"));

        let dbs = drv.list_databases().await.unwrap();
        assert_eq!(dbs, vec!["ANALYTICS", "RAW_DATA"]);
        let schema = drv.get_schema("ANALYTICS", None).await.unwrap();
        assert_eq!(schema.objects.len(), 2);
        assert_eq!(schema.objects[0].name, "USERS");
        assert_eq!(schema.objects[0].kind, "table");
        assert!(!schema.objects[0].columns[0].nullable);
        assert_eq!(schema.objects[1].kind, "view");
        assert_eq!(
            drv.view_definition("ANALYTICS", Some("PUBLIC"), "USERS_V")
                .await
                .unwrap()
                .as_deref(),
            Some("SELECT ID FROM USERS")
        );
        let routines = drv.list_routines("ANALYTICS").await.unwrap();
        assert_eq!(routines.len(), 1);
        assert_eq!(routines[0].name, "ADD_ONE");

        let page = drv
            .fetch_page(
                "ANALYTICS",
                PageRequest {
                    object: "PUBLIC.USERS".into(),
                    limit: 2,
                    offset: 4,
                    sort: vec![SortSpec {
                        column: "ID".into(),
                        direction: SortDirection::Asc,
                    }],
                    filter: Some("ID > 0".into()),
                    include_row_id: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total_count, Some(12));
        assert_eq!(page.rows.len(), 2);

        // Layer 2 Classifier block: must reject BEFORE sending HTTP POST.
        let hits_before = pat_rec.lock().unwrap().len();
        for bad in [
            "SELECT SYSTEM$CANCEL_QUERY('q1')",
            "COPY INTO my_table FROM @my_stage",
            "CALL my_proc()",
            "DROP TABLE USERS",
            "SELECT 1; DELETE FROM USERS",
        ] {
            let err = drv.execute_read("ANALYTICS", bad, None).await.unwrap_err();
            assert!(
                matches!(err, MantaError::QueryRejected(_)),
                "{bad} -> {err:?}"
            );
        }
        assert_eq!(pat_rec.lock().unwrap().len(), hits_before);

        // Stateless SQL API v2 must advertise `supports_transactions: false` and reject cross-request tx.
        assert!(!drv.capabilities().supports_transactions);
        assert!(matches!(
            drv.execute_script("ANALYTICS", &["INSERT INTO T VALUES (1)".into()], true, None)
                .await
                .unwrap_err(),
            MantaError::Unsupported(_)
        ));
        let script_res = drv
            .execute_script(
                "ANALYTICS",
                &[
                    "INSERT INTO T VALUES (1)".into(),
                    "INSERT INTO T VALUES (2)".into(),
                ],
                false,
                None,
            )
            .await
            .unwrap();
        assert_eq!(script_res.statements_executed, 2);

        let (_tx_bad1, rx_bad1) = tokio::sync::mpsc::channel(1);
        let (ptx_bad1, _prx_bad1) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            drv.import_rows(
                "ANALYTICS",
                RowImportPlan {
                    create_table_sql: None,
                    target_table: "PUBLIC.USERS".into(),
                    columns: vec!["ID".into()],
                    single_transaction: true,
                    on_error: RowErrorPolicy::StopKeep,
                },
                rx_bad1,
                ptx_bad1,
            )
            .await
            .unwrap_err(),
            MantaError::Unsupported(_)
        ));

        let (_tx_bad2, rx_bad2) = tokio::sync::mpsc::channel(1);
        let (ptx_bad2, _prx_bad2) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            drv.import_rows(
                "ANALYTICS",
                RowImportPlan {
                    create_table_sql: None,
                    target_table: "PUBLIC.USERS".into(),
                    columns: vec!["ID".into()],
                    single_transaction: false,
                    on_error: RowErrorPolicy::Rollback,
                },
                rx_bad2,
                ptx_bad2,
            )
            .await
            .unwrap_err(),
            MantaError::Unsupported(_)
        ));

        let (_stx_bad, srx_bad) = tokio::sync::mpsc::channel(1);
        let (sptx_bad, _sprx_bad) = tokio::sync::mpsc::channel(1);
        assert!(matches!(
            drv.import_sql("ANALYTICS", true, false, srx_bad, sptx_bad)
                .await
                .unwrap_err(),
            MantaError::Unsupported(_)
        ));

        // `import_rows` and `import_sql` work cleanly.
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (ptx, mut prx) = tokio::sync::mpsc::channel(4);
        tx.send(ImportBatchMsg::Batch(vec![ImportedRow {
            row_number: 1,
            values: vec![Value::Int(1)],
        }]))
        .await
        .unwrap();
        tx.send(ImportBatchMsg::Finish).await.unwrap();
        let imp = drv
            .import_rows(
                "ANALYTICS",
                RowImportPlan {
                    create_table_sql: None,
                    target_table: "PUBLIC.USERS".into(),
                    columns: vec!["ID".into()],
                    single_transaction: false,
                    on_error: RowErrorPolicy::StopKeep,
                },
                rx,
                ptx,
            )
            .await
            .unwrap();
        assert_eq!(imp.inserted, 1);
        let _ = prx.recv().await;

        let (stx, srx) = tokio::sync::mpsc::channel(4);
        let (sptx, _sprx) = tokio::sync::mpsc::channel(4);
        stx.send(SqlStreamMsg::Statement(SqlChunk {
            index: 1,
            line: 1,
            sql: "INSERT INTO T VALUES (3)".into(),
        }))
        .await
        .unwrap();
        stx.send(SqlStreamMsg::Finish).await.unwrap();
        let simp = drv
            .import_sql("ANALYTICS", false, false, srx, sptx)
            .await
            .unwrap();
        assert_eq!(simp.executed, 1);

        // `apply_edits` must return Unsupported.
        assert!(matches!(
            drv.apply_edits("ANALYTICS", "USERS", &[])
                .await
                .unwrap_err(),
            MantaError::Unsupported(_)
        ));
        drv.close().await.unwrap();
        pat_srv.abort();

        // 2. OAuth2 PKCE + 401 refresh + persist
        let (oa_port, _oa_rec, oa_srv) = spawn_mock_http(|req, _| {
            if req.method == "POST" && req.target == "/oauth/token-request" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "access_token": "oauth-fresh-tok",
                        "refresh_token": "oauth-rt-2",
                        "expires_in": 3600
                    }),
                );
            }
            if req.method == "POST" && req.target == "/api/v2/statements" {
                assert_eq!(
                    req.header("x-snowflake-authorization-token-type"),
                    Some("OAUTH")
                );
                if req.header("authorization") == Some("Bearer oauth-stale-tok") {
                    return MockHttpReply::json(
                        "401 Unauthorized",
                        serde_json::json!({"message": "OAuth access token expired"}),
                    );
                }
                assert_eq!(req.header("authorization"), Some("Bearer oauth-fresh-tok"));
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "resultSetMetaData": {"rowType": [{"name": "1", "type": "fixed", "scale": 0}]},
                        "data": [["1"]]
                    }),
                );
            }
            panic!("unexpected oauth request: {} {}", req.method, req.target);
        })
        .await;

        let mut oa_cfg = snowflake_cfg(oa_port, "xy12345", SnowflakeAuthMode::OAuthPkce);
        if let Some(EngineOptions::Snowflake {
            oauth_client_id, ..
        }) = oa_cfg.engine_options.as_mut()
        {
            *oauth_client_id = Some("cid-123".into());
        }
        let oa_secrets = ResolvedSecrets {
            oauth_access_token: Some("oauth-stale-tok".into()),
            oauth_refresh_token: Some("oauth-rt-1".into()),
            oauth_expires_at: Some(i64::MAX / 2),
            ..Default::default()
        };
        let oa_persisted = Arc::new(Mutex::new(Vec::<OAuthTokenSet>::new()));
        let oa_cb = oa_persisted.clone();
        let oa_drv = SnowflakeDriver::connect(
            &oa_cfg,
            &oa_secrets,
            test_ssh(),
            Some(Arc::new(move |t| {
                oa_cb.lock().unwrap().push(t);
                Ok(())
            })),
        )
        .await
        .unwrap();
        assert_eq!(oa_persisted.lock().unwrap().len(), 1);
        assert_eq!(
            oa_persisted.lock().unwrap()[0].access_token,
            "oauth-fresh-tok"
        );
        oa_drv.close().await.unwrap();
        oa_srv.abort();

        // 3. Legacy Password auth via v1 login-request
        let (pw_port, _pw_rec, pw_srv) = spawn_mock_http(|req, _| {
            if req.method == "POST" && req.target.starts_with("/session/v1/login-request") {
                let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                assert_eq!(body["data"]["LOGIN_NAME"], "alice");
                assert_eq!(body["data"]["PASSWORD"], "super-pw-secret");
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "data": {
                            "token": "pw-sess-tok",
                            "masterToken": "pw-master-tok",
                            "validityInSeconds": 3600,
                            "masterValidityInSeconds": 14400
                        }
                    }),
                );
            }
            if req.method == "POST" && req.target.starts_with("/queries/v1/query-request") {
                assert_eq!(
                    req.header("authorization"),
                    Some(r#"Snowflake Token="pw-sess-tok""#)
                );
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "data": {
                            "queryId": "q-pw",
                            "rowtype": [{"name": "1", "type": "fixed", "scale": 0}],
                            "rowset": [["1"]]
                        }
                    }),
                );
            }
            panic!("unexpected pw request: {} {}", req.method, req.target);
        })
        .await;

        let pw_cfg = snowflake_cfg(pw_port, "xy12345", SnowflakeAuthMode::Password);
        let pw_secrets = ResolvedSecrets {
            password: Some("super-pw-secret".into()),
            ..Default::default()
        };
        let pw_drv = SnowflakeDriver::connect(&pw_cfg, &pw_secrets, test_ssh(), None)
            .await
            .unwrap();
        let dbg = format!("{pw_drv:?}");
        assert!(!dbg.contains("super-pw-secret"));
        assert!(!dbg.contains("pw-sess-tok"));
        assert!(!dbg.contains("pw-master-tok"));
        pw_drv.close().await.unwrap();
        pw_srv.abort();

        // 4. SSRF / host injection validation and DriverRegistry registration
        let mut reg = DriverRegistry::new();
        register_builtin_drivers(&mut reg, test_ssh());
        assert!(reg.supports(EngineKind::Snowflake));

        for bad_acct in ["", "bad acct", "a@b.com", "evil.com/x", "evil.com?x", "evil.com#x", "evil.com:99", "..bad"] {
            let bad_cfg = snowflake_cfg(443, bad_acct, SnowflakeAuthMode::Pat);
            let err = SnowflakeDriver::connect(&bad_cfg, &pat_secrets, test_ssh(), None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, MantaError::Auth(_) | MantaError::Connection(_)),
                "expected error for {bad_acct:?}, got {err:?}"
            );
        }

        // 5. Gzip bomb & chunk URL SSRF validation
        let prod_base = "https://xy12345.snowflakecomputing.com";
        assert!(
            validate_s3_chunk_url(
                "https://sfc-prod.s3.amazonaws.com/chunk1?X-Amz-Signature=abc",
                prod_base,
            )
            .is_ok()
        );
        assert!(
            validate_s3_chunk_url(
                "https://myacct.blob.core.windows.net/stage/chunk1?sv=2023",
                prod_base,
            )
            .is_ok()
        );
        assert!(
            validate_s3_chunk_url("https://storage.googleapis.com/bucket/chunk1", prod_base).is_ok()
        );
        assert!(
            validate_s3_chunk_url(
                "https://xy12345.snowflakecomputing.com/files/chunk1",
                prod_base,
            )
            .is_ok()
        );
        for bad_url in [
            "http://evil.example.com/chunk1",
            "https://evil.example.com/chunk1",
            "https://169.254.169.254/latest/meta-data/",
            "https://10.0.0.1/chunk1",
            "https://127.0.0.1/chunk1",
            "http://127.0.0.1:8080/chunk1",
            "https://amazonaws.com/chunk1",
            "https://user:pass@sfc.s3.amazonaws.com/chunk",
        ] {
            assert!(
                validate_s3_chunk_url(bad_url, prod_base).is_err(),
                "expected SSRF URL rejection for {bad_url}"
            );
        }
        assert!(validate_s3_chunk_url("http://127.0.0.1:8080/chunk1", "http://127.0.0.1:9000").is_ok());

        // 6. Bracketless Snowflake chunk parsing + gzip bomb protection
        let bracketless = parse_v1_chunk_rows(br#"["1","a"],["2","b"],"#).unwrap();
        assert_eq!(bracketless.len(), 2);

        let mut bomb_enc = GzEncoder::new(Vec::new(), Compression::default());
        bomb_enc.write_all(&vec![b'a'; 512]).unwrap();
        let bomb_gz = bomb_enc.finish().unwrap();
        let bomb_err = decode_maybe_gzip_with_limit(&bomb_gz, 64).unwrap_err();
        assert!(bomb_err.to_string().contains("64 byte safety limit"));

        // 7. EXPLAIN USING TABULAR read vs write classification & base_url_override
        let mut bu_cfg = snowflake_cfg(443, "xy12345", SnowflakeAuthMode::Pat);
        bu_cfg.host = None;
        let (bu_port, _bu_rec, bu_srv) = spawn_mock_http(|req, _| {
            let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
            let sql = body["statement"].as_str().unwrap();
            MockHttpReply::json(
                "200 OK",
                serde_json::json!({
                    "resultSetMetaData": {"rowType": [{"name": "step", "type": "text"}]},
                    "data": [[sql]]
                }),
            )
        })
        .await;
        let bu_drv = SnowflakeDriver::connect_with_base_url(
            &bu_cfg,
            &pat_secrets,
            test_ssh(),
            None,
            Some(&format!("http://127.0.0.1:{bu_port}")),
        )
        .await
        .unwrap();
        let explain_res = bu_drv
            .execute_read("ANALYTICS", "EXPLAIN USING TABULAR SELECT 1", None)
            .await
            .unwrap();
        assert_eq!(explain_res.rows.len(), 1);
        let explain_bad = bu_drv
            .execute_read("ANALYTICS", "EXPLAIN USING TABULAR DELETE FROM USERS", None)
            .await
            .unwrap_err();
        assert!(matches!(explain_bad, MantaError::QueryRejected(_)));
        bu_drv.close().await.unwrap();
        bu_srv.abort();

        assert!(
            SnowflakeDriver::connect_with_base_url(
                &bu_cfg,
                &pat_secrets,
                test_ssh(),
                None,
                Some("http://evil.example.com"),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn snowflake_v1_switches_db_context_relogins_password_and_redacts_s3_errors() {
        let seen_sqls = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_sqls_srv = seen_sqls.clone();
        let login_calls = Arc::new(AtomicUsize::new(0));
        let login_calls_srv = login_calls.clone();
        let login_targets = Arc::new(Mutex::new(Vec::<String>::new()));
        let login_targets_srv = login_targets.clone();
        let renew_calls = Arc::new(AtomicUsize::new(0));
        let renew_calls_srv = renew_calls.clone();

        // Ephemeral dead TCP port for guaranteed connection-refused error on S3 chunk download.
        let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead_listener.local_addr().unwrap().port();
        drop(dead_listener);

        let (port, _rec, srv) = spawn_mock_http(move |req, _| {
            if req.method == "POST" && req.target.starts_with("/session/v1/login-request") {
                login_targets_srv.lock().unwrap().push(req.target.clone());
                let n = login_calls_srv.fetch_add(1, Ordering::SeqCst);
                let (tok, db_name) = if n == 0 {
                    ("sess-1", "ANALYTICS")
                } else {
                    assert!(
                        req.target.contains("databaseName=OTHER_DB"),
                        "expected re-login to preserve OTHER_DB, got {}",
                        req.target
                    );
                    assert!(
                        req.target.contains("schemaName=PUBLIC"),
                        "expected re-login to preserve PUBLIC, got {}",
                        req.target
                    );
                    assert!(
                        !req.target.contains("databaseName=ANALYTICS"),
                        "re-login unexpectedly sent stale ANALYTICS: {}",
                        req.target
                    );
                    ("sess-relogin-2", "OTHER_DB")
                };
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "data": {
                            "token": tok,
                            "masterToken": "master-1",
                            "validityInSeconds": 3600,
                            "sessionInfo": {
                                "databaseName": db_name,
                                "schemaName": "PUBLIC"
                            }
                        }
                    }),
                );
            }
            if req.method == "POST" && req.target == "/session/token-request" {
                renew_calls_srv.fetch_add(1, Ordering::SeqCst);
                return MockHttpReply::json(
                    "401 Unauthorized",
                    serde_json::json!({"success": false, "code": "390114", "message": "Master token expired"}),
                );
            }
            if req.method == "POST" && req.target.starts_with("/queries/v1/query-request") {
                let auth = req.header("authorization").unwrap_or("");
                let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let sql = body["sqlText"].as_str().unwrap_or("").to_string();
                if sql.contains("TRIGGER_RELOGIN") && auth == r#"Snowflake Token="sess-1""# {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "success": false,
                            "code": "390112",
                            "message": "Session expired"
                        }),
                    );
                }
                seen_sqls_srv.lock().unwrap().push(sql.clone());
                if sql.contains("FAIL_CHUNK_ERR") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "success": true,
                            "data": {
                                "queryId": "q-dead-chunk",
                                "rowtype": [{"name": "ID", "type": "fixed", "scale": 0}],
                                "chunks": [{
                                    "url": format!(
                                        "http://127.0.0.1:{dead_port}/chunk1?X-Amz-Signature=SECRET_SIG&X-Amz-Security-Token=SECRET_TOK"
                                    )
                                }]
                            }
                        }),
                    );
                }
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "data": {
                            "queryId": "q-ok",
                            "rowtype": [{"name": "V", "type": "fixed", "scale": 0}],
                            "rowset": [["42"]]
                        }
                    }),
                );
            }
            panic!("unexpected request: {} {}", req.method, req.target);
        })
        .await;

        let cfg = snowflake_cfg(port, "xy12345", SnowflakeAuthMode::Password);
        let secrets = ResolvedSecrets {
            password: Some("super-pw-secret".into()),
            ..Default::default()
        };
        let drv = SnowflakeDriver::connect(&cfg, &secrets, test_ssh(), None)
            .await
            .unwrap();
        assert!(drv.capabilities().supports_transactions);

        // 1. Cross-database query on SessionV1Transport must switch DB context via USE DATABASE.
        let r1 = drv
            .execute_read("OTHER_DB", "SELECT 1 AS V", None)
            .await
            .unwrap();
        assert_eq!(r1.rows[0][0], Value::Int(42));
        {
            let sqls = seen_sqls.lock().unwrap();
            assert_eq!(
                sqls.as_slice(),
                &[
                    "SELECT 1".to_string(),
                    r#"USE DATABASE "OTHER_DB""#.to_string(),
                    r#"USE SCHEMA "PUBLIC""#.to_string(),
                    "SELECT 1 AS V".to_string()
                ]
            );
        }

        // 2. Subsequent query on OTHER_DB should not re-issue USE DATABASE.
        let _ = drv
            .execute_read("OTHER_DB", "SELECT 2 AS V", None)
            .await
            .unwrap();
        assert_eq!(
            seen_sqls.lock().unwrap().last().unwrap(),
            "SELECT 2 AS V"
        );

        // 3. v1 execute_script with wrap_tx: true executes BEGIN -> stmts -> COMMIT.
        let sc = drv
            .execute_script(
                "OTHER_DB",
                &["INSERT INTO T VALUES (1)".into()],
                true,
                None,
            )
            .await
            .unwrap();
        assert_eq!(sc.statements_executed, 1);
        {
            let sqls = seen_sqls.lock().unwrap();
            let tail = &sqls[sqls.len() - 3..];
            assert_eq!(tail, &["BEGIN", "INSERT INTO T VALUES (1)", "COMMIT"]);
        }

        // 4. Master-token renewal failure falls back to V1PasswordFallback::Password re-login
        // while preserving switched `(OTHER_DB, PUBLIC)` session context.
        let r2 = drv
            .execute_read("OTHER_DB", "SELECT TRIGGER_RELOGIN AS V", None)
            .await
            .unwrap();
        assert_eq!(r2.rows[0][0], Value::Int(42));
        assert_eq!(renew_calls.load(Ordering::SeqCst), 1);
        assert_eq!(login_calls.load(Ordering::SeqCst), 2);
        {
            let targets = login_targets.lock().unwrap();
            assert_eq!(targets.len(), 2);
            assert!(targets[1].contains("databaseName=OTHER_DB"), "{}", targets[1]);
            assert!(targets[1].contains("schemaName=PUBLIC"), "{}", targets[1]);
            assert!(!targets[1].contains("databaseName=ANALYTICS"), "{}", targets[1]);
        }
        // Subsequent query on OTHER_DB after re-login must still not need USE DATABASE.
        let _ = drv
            .execute_read("OTHER_DB", "SELECT 3 AS V", None)
            .await
            .unwrap();
        assert_eq!(
            seen_sqls.lock().unwrap().last().unwrap(),
            "SELECT 3 AS V"
        );

        // 5. Presigned S3 chunk download errors strip query credentials.
        let err = drv
            .execute_read("OTHER_DB", "SELECT FAIL_CHUNK_ERR", None)
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("SECRET_SIG"), "leaked sig in {msg}");
        assert!(!msg.contains("SECRET_TOK"), "leaked tok in {msg}");

        drv.close().await.unwrap();
        srv.abort();
    }

    #[tokio::test]
    async fn snowflake_hardening_temporal_streams_redirects_and_close_cancel() {
        // 1. cfg.host = Some("") keeps tls_enabled = true even if cfg.tls.enabled = false.
        let mut empty_host_cfg = snowflake_cfg(443, "xy12345", SnowflakeAuthMode::Pat);
        empty_host_cfg.host = Some("   ".into());
        empty_host_cfg.port = None;
        empty_host_cfg.tls.enabled = false;
        let ep = resolve_endpoint(&empty_host_cfg, "xy12345", None).unwrap();
        assert!(ep.tls_enabled);
        assert_eq!(ep.remote_host, "xy12345.snowflakecomputing.com");

        // 2. Tightened validate_handle checks.
        assert!(validate_handle("01b2c3_d-4").is_ok());
        for bad_h in ["", " h1", "h1 ", "h1\n", "h1\r", "a%20b", "a/b", "a..b", "a?b"] {
            assert!(
                validate_handle(bad_h).is_err(),
                "expected validate_handle error for {bad_h:?}"
            );
        }

        // 3. Unconditional BEGIN ENCRYPTED PRIVATE KEY check (even with passphrase = None).
        let enc_cfg = snowflake_cfg(443, "xy12345", SnowflakeAuthMode::KeyPair);
        let enc_secrets = ResolvedSecrets {
            private_key_pem: Some(
                "-----BEGIN ENCRYPTED PRIVATE KEY-----\nMII...\n-----END ENCRYPTED PRIVATE KEY-----"
                    .into(),
            ),
            ..Default::default()
        };
        let enc_err = SnowflakeDriver::connect(&enc_cfg, &enc_secrets, test_ssh(), None)
            .await
            .unwrap_err();
        assert!(
            enc_err
                .to_string()
                .contains("openssl pkcs8 -topk8 -nocrypt"),
            "got {enc_err:?}"
        );

        // 4. Snowflake wire epoch temporal decoding & ISO fallback.
        assert_eq!(
            decode_snowflake_value(serde_json::json!("19723"), "DATE", None),
            Value::Text("2024-01-01".into())
        );
        assert_eq!(
            decode_snowflake_value(serde_json::json!("-1"), "DATE", None),
            Value::Text("1969-12-31".into())
        );
        assert_eq!(
            decode_snowflake_value(serde_json::json!("2024-05-06"), "DATE", None),
            Value::Text("2024-05-06".into())
        );
        assert_eq!(
            decode_snowflake_value(serde_json::json!("45296.120"), "TIME", None),
            Value::Text("12:34:56.12".into())
        );
        assert_eq!(
            decode_snowflake_value(serde_json::json!("12:34:56"), "TIME", None),
            Value::Text("12:34:56".into())
        );
        assert_eq!(
            decode_snowflake_value(serde_json::json!("1704067200.123000"), "TIMESTAMP_NTZ", None),
            Value::Text("2024-01-01 00:00:00.123".into())
        );
        assert_eq!(
            decode_snowflake_value(serde_json::json!("-0.25"), "TIMESTAMP_LTZ", None),
            Value::Text("1969-12-31 23:59:59.75".into())
        );
        assert_eq!(
            decode_snowflake_value(
                serde_json::json!("2026-12-17 10:00:00.000"),
                "TIMESTAMP_NTZ",
                None
            ),
            Value::Text("2026-12-17 10:00:00.000".into())
        );
        assert_eq!(
            decode_snowflake_value(serde_json::json!("1704067200.123 1440"), "TIMESTAMP_TZ", None),
            Value::Text("2024-01-01 00:00:00.123+00:00".into())
        );
        assert_eq!(
            decode_snowflake_value(serde_json::json!("1704067200 1140"), "TIMESTAMP_TZ", None),
            Value::Text("2023-12-31 19:00:00-05:00".into())
        );
        assert_eq!(
            decode_snowflake_value(
                serde_json::json!("2024-01-01 00:00:00.123 +0000"),
                "TIMESTAMP_TZ",
                None
            ),
            Value::Text("2024-01-01 00:00:00.123 +0000".into())
        );

        // 5. v2 single-partition stream untracks active_queries + receiver drop + close() cancels once.
        let v2_cancels = Arc::new(AtomicUsize::new(0));
        let v2_cancels_srv = v2_cancels.clone();
        let v2_poll = Arc::new(AtomicUsize::new(0));
        let v2_poll_srv = v2_poll.clone();
        let (v2_port, _v2_rec, v2_srv) = spawn_mock_http(move |req, _| {
            if req.method == "POST" && req.target == "/api/v2/statements" {
                let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let sql = body["statement"].as_str().unwrap_or("");
                if sql == "SELECT 1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "resultSetMetaData": {"rowType": [{"name": "1", "type": "fixed", "scale": 0}]},
                            "data": [["1"]]
                        }),
                    );
                }
                if sql.contains("ASYNC_1PART") {
                    return MockHttpReply::json(
                        "202 Accepted",
                        serde_json::json!({
                            "code": "333334",
                            "statementHandle": "h-1part",
                            "statementStatusUrl": "/api/v2/statements/h-1part"
                        }),
                    );
                }
                if sql.contains("MULTI_DROP") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "statementHandle": "h-multi-drop",
                            "resultSetMetaData": {
                                "partitionInfo": [{}, {}],
                                "rowType": [{"name": "ID", "type": "fixed", "scale": 0}]
                            },
                            "data": [["1"]]
                        }),
                    );
                }
            }
            if req.method == "GET" && req.target == "/api/v2/statements/h-1part" {
                let n = v2_poll_srv.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return MockHttpReply::json(
                        "202 Accepted",
                        serde_json::json!({"code": "333334", "statementHandle": "h-1part"}),
                    );
                }
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "statementHandle": "h-1part",
                        "resultSetMetaData": {
                            "partitionInfo": [{}],
                            "rowType": [{"name": "ID", "type": "fixed", "scale": 0}]
                        },
                        "data": [["10"]]
                    }),
                );
            }
            if req.method == "POST" && req.target == "/api/v2/statements/h-multi-drop/cancel" {
                v2_cancels_srv.fetch_add(1, Ordering::SeqCst);
                return MockHttpReply::json("200 OK", serde_json::json!({"code": "090001"}));
            }
            panic!("unexpected v2 request: {} {}", req.method, req.target);
        })
        .await;

        let v2_cfg = snowflake_cfg(v2_port, "xy12345", SnowflakeAuthMode::Pat);
        let pat_sec = ResolvedSecrets {
            access_token: Some("pat-tok".into()),
            ..Default::default()
        };
        let v2_drv = SnowflakeDriver::connect(&v2_cfg, &pat_sec, test_ssh(), None)
            .await
            .unwrap();

        let (stx, mut srx) = tokio::sync::mpsc::channel(4);
        let cnt = v2_drv
            .stream_read("ANALYTICS", ReadSource::Query("SELECT ASYNC_1PART".into()), 10, stx)
            .await
            .unwrap();
        assert_eq!(cnt, 1);
        while srx.recv().await.is_some() {}
        // Single-partition stream must have untracked h-1part so close() does not cancel it.
        v2_drv.close().await.unwrap();
        assert_eq!(v2_cancels.load(Ordering::SeqCst), 0);

        // Receiver drop on multi-partition stream cancels exactly once even if close() is called after.
        let v2_drv2 = SnowflakeDriver::connect(&v2_cfg, &pat_sec, test_ssh(), None)
            .await
            .unwrap();
        let (stx2, srx2) = tokio::sync::mpsc::channel(1);
        drop(srx2);
        let _ = v2_drv2
            .stream_read("ANALYTICS", ReadSource::Query("SELECT MULTI_DROP".into()), 10, stx2)
            .await
            .unwrap();
        v2_drv2.close().await.unwrap();
        assert_eq!(v2_cancels.load(Ordering::SeqCst), 1);
        v2_srv.abort();

        // 6. v1: cross-origin getResultUrl rejection, chunkHeaders Authorization/Cookie stripping, and 302 redirect rejection.
        let (s3_port, s3_rec, s3_srv) = spawn_mock_http(|req, _| {
            if req.target == "/redir" {
                return MockHttpReply {
                    status: "302 Found",
                    headers: vec![("Location".into(), "https://evil.example.com/steal".into())],
                    body: Vec::new(),
                    delay: Duration::ZERO,
                };
            }
            assert!(req.header("authorization").is_none());
            assert!(req.header("cookie").is_none());
            assert_ne!(req.header("host"), Some("evil.example.com"));
            assert_eq!(
                req.header("x-amz-server-side-encryption-customer-algorithm"),
                Some("AES256")
            );
            let mut gz = GzEncoder::new(Vec::new(), Compression::default());
            gz.write_all(br#"["7"]"#).unwrap();
            MockHttpReply {
                status: "200 OK",
                headers: vec![("Content-Encoding".into(), "gzip".into())],
                body: gz.finish().unwrap(),
                delay: Duration::ZERO,
            }
        })
        .await;

        let (v1_port, _v1_rec, v1_srv) = spawn_mock_http(move |req, _| {
            if req.method == "POST" && req.target.starts_with("/session/v1/login-request") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "data": {
                            "token": "v1-tok",
                            "validityInSeconds": 3600,
                            "sessionInfo": {"databaseName": "ANALYTICS"}
                        }
                    }),
                );
            }
            if req.method == "POST" && req.target.starts_with("/queries/v1/query-request") {
                let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let sql = body["sqlText"].as_str().unwrap_or("");
                if sql == "SELECT 1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "success": true,
                            "data": {
                                "queryId": "q-ping",
                                "rowtype": [{"name": "1", "type": "fixed", "scale": 0}],
                                "rowset": [["1"]]
                            }
                        }),
                    );
                }
                if sql.contains("CROSS_ORIGIN_POLL") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "success": true,
                            "code": "333334",
                            "data": {
                                "queryId": "q-xorig",
                                "getResultUrl": "https://evil.example.com/steal"
                            }
                        }),
                    );
                }
                if sql.contains("REDIR_CHUNK") {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "success": true,
                            "data": {
                                "queryId": "q-redir",
                                "rowtype": [{"name": "ID", "type": "fixed", "scale": 0}],
                                "chunks": [{"url": format!("http://127.0.0.1:{s3_port}/redir")}]
                            }
                        }),
                    );
                }
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "data": {
                            "queryId": "q-hdrs",
                            "rowtype": [{"name": "ID", "type": "fixed", "scale": 0}],
                            "chunks": [{"url": format!("http://127.0.0.1:{s3_port}/ok")}],
                            "chunkHeaders": {
                                "Authorization": "Bearer secret-should-strip",
                                "Cookie": "sid=secret-cookie",
                                "Host": "evil.example.com",
                                "x-amz-server-side-encryption-customer-algorithm": "AES256"
                            }
                        }
                    }),
                );
            }
            panic!("unexpected v1 request: {} {}", req.method, req.target);
        })
        .await;

        let v1_cfg = snowflake_cfg(v1_port, "xy12345", SnowflakeAuthMode::Password);
        let v1_sec = ResolvedSecrets {
            password: Some("pw".into()),
            ..Default::default()
        };
        let v1_drv = SnowflakeDriver::connect(&v1_cfg, &v1_sec, test_ssh(), None)
            .await
            .unwrap();

        let xorig_err = v1_drv
            .execute_read("ANALYTICS", "SELECT CROSS_ORIGIN_POLL", None)
            .await
            .unwrap_err();
        assert!(xorig_err.to_string().contains("cross-origin"), "{xorig_err:?}");

        let redir_err = v1_drv
            .execute_read("ANALYTICS", "SELECT REDIR_CHUNK", None)
            .await
            .unwrap_err();
        assert!(redir_err.to_string().contains("302"), "{redir_err:?}");

        let hdr_res = v1_drv
            .execute_read("ANALYTICS", "SELECT HDR_TEST", None)
            .await
            .unwrap();
        assert_eq!(hdr_res.rows[0][0], Value::Int(7));
        assert_eq!(s3_rec.lock().unwrap().len(), 2);

        v1_drv.close().await.unwrap();
        v1_srv.abort();
        s3_srv.abort();

        // 7. Calling `close()` while a v1 query is actively polling sends `/queries/v1/abort-request`.
        let v1_abort_hits = Arc::new(AtomicUsize::new(0));
        let v1_abort_hits_srv = v1_abort_hits.clone();
        let (v1_c_port, _v1_c_rec, v1_c_srv) = spawn_mock_http(move |req, _| {
            if req.method == "POST" && req.target.starts_with("/session/v1/login-request") {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({"success": true, "data": {"token": "v1-c-tok", "validityInSeconds": 3600}}),
                );
            }
            if req.method == "POST" && req.target.starts_with("/queries/v1/query-request") {
                let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let sql = body["sqlText"].as_str().unwrap_or("");
                if sql == "SELECT 1" {
                    return MockHttpReply::json(
                        "200 OK",
                        serde_json::json!({
                            "success": true,
                            "data": {
                                "queryId": "q-ping",
                                "rowtype": [{"name": "1", "type": "fixed", "scale": 0}],
                                "rowset": [["1"]]
                            }
                        }),
                    );
                }
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({
                        "success": true,
                        "code": "333334",
                        "data": {"queryId": "q-close-me", "getResultUrl": "/monitoring/queries/q-close-me"}
                    }),
                );
            }
            if req.method == "GET" && req.target == "/monitoring/queries/q-close-me" {
                return MockHttpReply::json(
                    "200 OK",
                    serde_json::json!({"success": true, "code": "333334", "data": {"queryId": "q-close-me"}}),
                )
                .with_delay(Duration::from_millis(80));
            }
            if req.method == "POST" && req.target.starts_with("/queries/v1/abort-request") {
                v1_abort_hits_srv.fetch_add(1, Ordering::SeqCst);
                return MockHttpReply::json("200 OK", serde_json::json!({"success": true}));
            }
            panic!("unexpected v1 close test req: {} {}", req.method, req.target);
        })
        .await;

        let v1_c_cfg = snowflake_cfg(v1_c_port, "xy12345", SnowflakeAuthMode::Password);
        let v1_c_drv = Arc::new(
            SnowflakeDriver::connect(&v1_c_cfg, &v1_sec, test_ssh(), None)
                .await
                .unwrap(),
        );
        let v1_c_task_drv = v1_c_drv.clone();
        let query_task = tokio::spawn(async move {
            v1_c_task_drv
                .execute_read("ANALYTICS", "SELECT CLOSE_ME", None)
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        v1_c_drv.close().await.unwrap();
        assert_eq!(v1_abort_hits.load(Ordering::SeqCst), 1);
        query_task.abort();
        v1_c_srv.abort();
    }
}
