//! GPUI-free domain logic for the Server Dashboard & Maintenance tab:
//! dialect SQL builders, session/metric parsers, filters, safety checks, and formatters.

mod bigquery;
mod clickhouse;
mod databricks;
pub mod dialect;
mod druid;
mod duckdb;
mod mongo;
mod mysql;
mod olap_mysql;
mod postgres;
mod redis;
mod redshift;
mod snowflake;
mod sqlite;
mod trino;

use crate::i18n::tr;
use crate::trf;
pub use dialect::{DashboardDialect, dashboard_dialect};

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use crate::grid::split_object_ref;
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{DataModel, DriverAdapter, QueryResult, Value};
use manta_core::MantaError;
use manta_core::keyvalue::KvCapabilities;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

/// Sub-tab inside a Server Dashboard workspace tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DashboardSubTab {
    Sessions,
    Maintenance,
    UsersRoles,
}

/// Returns true when the engine supports inspecting users/roles and building GRANT/REVOKE SQL.
pub fn supports_users_roles(engine: EngineKind) -> bool {
    dashboard_dialect(engine)
        .as_supported()
        .is_some_and(|d| d.supports_users_roles())
}

/// Returns true when the engine exposes live server sessions and metrics.
pub fn supports_sessions(engine: EngineKind) -> bool {
    dashboard_dialect(engine)
        .as_supported()
        .is_some_and(|d| d.supports_sessions())
}

/// Default sub-tab opened for `engine`.
pub fn default_sub_tab(engine: EngineKind) -> DashboardSubTab {
    if supports_sessions(engine) {
        DashboardSubTab::Sessions
    } else {
        DashboardSubTab::Maintenance
    }
}

/// One live backend session reported by the database server.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerSession {
    pub id: String,
    pub user: String,
    pub database: String,
    pub state: String,
    pub command: String,
    pub duration_secs: Option<f64>,
    pub wait_event: Option<String>,
    pub client_addr: Option<String>,
    pub query: String,
    pub is_self: bool,
    pub is_active: bool,
    /// The node of a cluster that has this session. Another node can use the same ID.
    pub node: Option<String>,
}

impl ServerSession {
    /// The ID, which is unique with the node.
    pub fn key(&self) -> String {
        match &self.node {
            Some(node) => trf!("{id} on {node}", id = self.id, node = node),
            None => self.id.clone(),
        }
    }

    /// Why no action can be taken against this session, whatever the access mode.
    pub fn action_refusal(&self) -> Option<&'static str> {
        self.node.as_ref().map(|_| {
            tr("Not available in a cluster, because an ID means another client on each node. Use \
             redis-cli with the address of the node.")
        })
    }
}

/// The server that gave a list of sessions. Another server can use the same IDs.
#[derive(Clone)]
pub struct SessionSource {
    /// Each change of the connection's settings leads to another driver.
    driver: Weak<dyn DriverAdapter>,
    changes: u64,
}

impl SessionSource {
    /// Call it before `driver` reads the list.
    pub fn new(driver: &Arc<dyn DriverAdapter>, database: &str) -> Self {
        Self { driver: Arc::downgrade(driver), changes: driver.kv_server_changes(database) }
    }

    /// Fails if `driver` leads to another server now.
    pub async fn check(
        &self,
        driver: &Arc<dyn DriverAdapter>,
        database: &str,
    ) -> manta_core::Result<()> {
        // A lost connection shows only when it is used, and the next one can lead elsewhere.
        if driver.engine().data_model() == DataModel::KeyValue {
            driver.execute_read(database, "PING", None).await?;
        }
        let same = Weak::ptr_eq(&self.driver, &Arc::downgrade(driver))
            && driver.kv_server_changes(database) == self.changes;
        if same {
            return Ok(());
        }
        Err(MantaError::Connection(
            tr("another server answers now, or the server was restarted, so the IDs of this list may \
             belong to other sessions. Nothing was sent. The list is read again")
                .into(),
        ))
    }
}

/// High-level summary metrics shown above the session list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerMetrics {
    pub active_connections: u64,
    pub total_connections: u64,
    pub max_connections: Option<u64>,
    pub uptime_secs: Option<u64>,
    pub server_version: Option<String>,
    /// Engine-specific metric pairs rendered as summary cards (e.g., Cache Hit, DB Size, Slow Queries).
    pub extra: Vec<(String, String)>,
    /// What is wrong on the server, one sentence each.
    pub problems: Vec<String>,
}

/// Action that can be taken against an active backend session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionAction {
    CancelQuery,
    TerminateSession,
}

impl SessionAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::CancelQuery => tr("Cancel query"),
            Self::TerminateSession => tr("Terminate session"),
        }
    }

    pub fn verb(self) -> &'static str {
        match self {
            Self::CancelQuery => tr("Cancel"),
            Self::TerminateSession => tr("Terminate"),
        }
    }
}

/// Builds the SQL statement to cancel a running query or terminate a session by ID.
/// Returns `None` for engines without session controls or empty/invalid IDs.
pub fn build_session_action_sql(
    engine: EngineKind,
    action: SessionAction,
    id: &str,
) -> Option<String> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    dashboard_dialect(engine)
        .as_supported()?
        .build_session_action_sql(action, id)
}

/// Why the server's reply to [`build_session_action_sql`] means that nothing happened.
pub fn session_action_problem(
    engine: EngineKind,
    id: &str,
    result: &QueryResult,
) -> Option<String> {
    dashboard_dialect(engine).as_supported()?.session_action_problem(id, result)
}

/// Checks whether a session action may run given the connection's `AccessMode` and `is_self`.
pub fn check_session_action(access: AccessMode, is_self: bool) -> Result<(), &'static str> {
    if access == AccessMode::ReadOnly {
        return Err(tr("Connection is read-only; cancelling or terminating sessions is disabled."));
    }
    if is_self {
        return Err(tr("Cannot cancel or terminate Manta's own inspection session."));
    }
    Ok(())
}

/// Returns the read-only SQL query listing sessions for `engine`.
pub fn sessions_query(engine: EngineKind) -> Option<&'static str> {
    dashboard_dialect(engine).as_supported()?.sessions_query()
}

/// Returns the primary read-only SQL query fetching server metrics for `engine`.
pub fn metrics_query(engine: EngineKind) -> Option<&'static str> {
    dashboard_dialect(engine).as_supported()?.metrics_query()
}

/// How many rows of [`metrics_query`] to read. `None` reads all of them.
pub fn metrics_row_limit(engine: EngineKind) -> Option<usize> {
    dashboard_dialect(engine).as_supported()?.metrics_row_limit()
}

/// Optional best-effort status query for MySQL/MariaDB (uptime, slow queries, questions).
/// May fail when `performance_schema` is disabled or privileges are restricted; callers ignore errors.
pub fn optional_status_query(engine: EngineKind) -> Option<&'static str> {
    dashboard_dialect(engine)
        .as_supported()?
        .optional_status_query()
}

pub(super) fn val_str(row: &[Value], idx: usize) -> String {
    match row.get(idx) {
        Some(Value::Text(s)) => s.clone(),
        Some(Value::Int(i)) => i.to_string(),
        Some(Value::Float(f)) => f.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
        _ => String::new(),
    }
}

pub(super) fn val_non_empty_str(row: &[Value], idx: usize) -> Option<String> {
    let s = val_str(row, idx);
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(super) fn val_i64(row: &[Value], idx: usize) -> Option<i64> {
    match row.get(idx) {
        Some(Value::Int(i)) => Some(*i),
        Some(Value::Float(f)) if f.is_finite() => Some(*f as i64),
        Some(Value::Text(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

pub(super) fn val_u64(row: &[Value], idx: usize) -> Option<u64> {
    val_i64(row, idx).and_then(|v| u64::try_from(v).ok())
}

pub(super) fn val_f64(row: &[Value], idx: usize) -> Option<f64> {
    match row.get(idx) {
        Some(Value::Float(f)) if f.is_finite() => Some(*f),
        Some(Value::Int(i)) => Some(*i as f64),
        Some(Value::Text(s)) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

pub(super) fn val_bool(row: &[Value], idx: usize) -> bool {
    match row.get(idx) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Int(i)) => *i != 0,
        Some(Value::Text(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "t" | "1"),
        _ => false,
    }
}

/// Parses rows returned by [`sessions_query`] for `engine`.
pub fn parse_sessions(engine: EngineKind, result: &QueryResult) -> Vec<ServerSession> {
    dashboard_dialect(engine)
        .as_supported()
        .map_or_else(Vec::new, |d| d.parse_sessions(result))
}

/// Parses server metrics from [`metrics_query`], optional [`optional_status_query`], and the
/// parsed session list (used to compute active & total connection counts).
pub fn parse_metrics(
    engine: EngineKind,
    sessions: &[ServerSession],
    primary: Option<&QueryResult>,
    status: Option<&QueryResult>,
) -> ServerMetrics {
    dashboard_dialect(engine).as_supported().map_or_else(
        || dialect::base_metrics(sessions),
        |d| d.parse_metrics(sessions, primary, status),
    )
}

/// Filters sessions by `active_only` and case-insensitive substring match over id, user,
/// database, state, command, client address, and query text.
pub fn filter_sessions<'a>(
    sessions: &'a [ServerSession],
    active_only: bool,
    search: &str,
) -> Vec<&'a ServerSession> {
    let needle = search.trim().to_ascii_lowercase();
    sessions
        .iter()
        .filter(|s| !active_only || s.is_active)
        .filter(|s| {
            if needle.is_empty() {
                return true;
            }
            s.id.to_ascii_lowercase().contains(&needle)
                || s.user.to_ascii_lowercase().contains(&needle)
                || s.database.to_ascii_lowercase().contains(&needle)
                || s.state.to_ascii_lowercase().contains(&needle)
                || s.command.to_ascii_lowercase().contains(&needle)
                || s.query.to_ascii_lowercase().contains(&needle)
                || [&s.client_addr, &s.node]
                    .into_iter()
                    .flatten()
                    .any(|text| text.to_ascii_lowercase().contains(&needle))
        })
        .collect()
}

/// How many sessions the table shows. Redis sends every client, and the table draws every row.
pub const MAX_LISTED_SESSIONS: usize = 200;

/// Says that the table shows only the first of `matching` sessions.
pub fn sessions_note(matching: usize) -> Option<String> {
    (matching > MAX_LISTED_SESSIONS).then(|| {
        trf!("The first {shown} of {matching} sessions are listed. Use Find Sessions \
             in the menu to narrow the list.", shown = MAX_LISTED_SESSIONS, matching = matching)
    })
}

/// Cuts a list that is too long, and says so. Each node of a cluster keeps the same share.
pub fn cut_sessions(sessions: &mut Vec<&ServerSession>) -> Option<String> {
    let matching = sessions.len();
    let mut shown: HashMap<Option<&str>, usize> = HashMap::new();
    sessions.iter().for_each(|s| *shown.entry(s.node.as_deref()).or_default() = 0);
    let nodes = shown.len();
    if nodes < 2 || matching <= MAX_LISTED_SESSIONS {
        sessions.truncate(MAX_LISTED_SESSIONS);
        return sessions_note(matching);
    }
    let share = (MAX_LISTED_SESSIONS / nodes).max(1);
    sessions.retain(|s| {
        let count = shown.entry(s.node.as_deref()).or_default();
        *count += 1;
        *count <= share
    });
    Some(trf!("{count} of {matching} sessions are listed, up to {share} of each node. Use Find Sessions in \
         the menu to narrow the list.", count = sessions.len(), matching = matching, share = share))
}

// ---------------------------------------------------------------- maintenance

/// Maintenance operation available in the Maintenance sub-tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MaintenanceOp {
    Vacuum,
    VacuumAnalyze,
    Analyze,
    Reindex,
    OptimizeTable,
    CheckTable,
    IntegrityCheck,
    Checkpoint,
    MongoValidate,
    MongoCollStats,
    MongoCompact,
    RedisSlowLog,
    RedisMemoryDoctor,
    RedisSlowLogReset,
    RedisBgSave,
    RedisRewriteAof,
}

/// Whether a maintenance operation targets the whole database, a single table, or either.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpScopeKind {
    DatabaseOnly,
    TableOnly,
    DatabaseOrTable,
}

impl MaintenanceOp {
    pub fn label(self) -> &'static str {
        match self {
            Self::Vacuum => "VACUUM",
            Self::VacuumAnalyze => "VACUUM ANALYZE",
            Self::Analyze => "ANALYZE",
            Self::Reindex => "REINDEX",
            Self::OptimizeTable => "OPTIMIZE TABLE",
            Self::CheckTable => "CHECK TABLE",
            Self::IntegrityCheck => tr("Integrity check"),
            Self::Checkpoint => "CHECKPOINT",
            Self::MongoValidate => tr("Validate Collection"),
            Self::MongoCollStats => tr("Collection Stats"),
            Self::MongoCompact => tr("Compact Collection"),
            Self::RedisSlowLog => tr("Slow log"),
            Self::RedisMemoryDoctor => tr("Memory doctor"),
            Self::RedisSlowLogReset => tr("Reset slow log"),
            Self::RedisBgSave => tr("Save to disk"),
            Self::RedisRewriteAof => tr("Rewrite AOF"),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Vacuum => tr("Reclaim dead tuple space without blocking normal reads/writes."),
            Self::VacuumAnalyze => tr("Reclaim dead space and refresh planner statistics in one pass."),
            Self::Analyze => tr("Collect fresh statistics so the query planner picks better plans."),
            Self::Reindex => tr("Rebuild indexes to remove bloat or recover corrupted index pages."),
            Self::OptimizeTable => tr("Reorganize table storage and reclaim unused space."),
            Self::CheckTable => tr("Verify table and index integrity for errors."),
            Self::IntegrityCheck => tr("Run read-only PRAGMA integrity_check over the SQLite file."),
            Self::Checkpoint => tr("Flush the DuckDB write-ahead log into the database file."),
            Self::MongoValidate => {
                tr("Verify collection data and index structure without modifying documents.")
            }
            Self::MongoCollStats => {
                tr("Inspect collection storage size, document count, and index sizes.")
            }
            Self::MongoCompact => {
                tr("Rewrite and defragment collection data and indexes to reclaim disk space.")
            }
            Self::RedisSlowLog => tr("Show the 100 newest commands that took too long to run."),
            Self::RedisMemoryDoctor => tr("Ask the server to look for problems with its memory use."),
            Self::RedisSlowLogReset => tr("Delete every entry of the slow log."),
            Self::RedisBgSave => tr("Start to write all databases to the RDB file in the background."),
            Self::RedisRewriteAof => {
                tr("Start to rewrite the append-only file in the background to make it smaller.")
            }
        }
    }

    /// True when the operation is strictly read-only and allowed on Read-Only connections.
    pub fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::IntegrityCheck
                | Self::MongoValidate
                | Self::MongoCollStats
                | Self::RedisSlowLog
                | Self::RedisMemoryDoctor
        )
    }

    /// True when the server only starts the work and answers before it is done.
    pub fn runs_in_background(self) -> bool {
        matches!(self, Self::RedisBgSave | Self::RedisRewriteAof)
    }

    /// Scope capability of `self` on `engine`.
    pub fn scope_kind(self, engine: EngineKind) -> OpScopeKind {
        dashboard_dialect(engine)
            .as_supported()
            .map_or(OpScopeKind::DatabaseOnly, |d| d.maintenance_scope_kind(self))
    }
}

/// Ordered list of maintenance operations supported by `engine`.
pub fn available_ops(engine: EngineKind) -> &'static [MaintenanceOp] {
    dashboard_dialect(engine)
        .as_supported()
        .map_or(&[], |d| d.available_ops())
}

/// The operations of `engine` that `server` has.
pub fn ops_of_server(engine: EngineKind, server: &KvCapabilities) -> Vec<MaintenanceOp> {
    let mut ops = available_ops(engine).to_vec();
    ops.retain(|op| match op {
        MaintenanceOp::RedisMemoryDoctor => server.memory_doctor,
        MaintenanceOp::RedisRewriteAof => server.rewrite_aof,
        _ => true,
    });
    ops
}

/// Concrete target for a maintenance operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceScope {
    Database,
    Table(String),
}

pub(super) fn resolve_table_ref(engine: EngineKind, scope: &MaintenanceScope) -> Option<String> {
    match scope {
        MaintenanceScope::Table(t) => {
            let trimmed = t.trim();
            (!trimmed.is_empty()).then(|| {
                let (schema, name) = split_object_ref(engine, trimmed);
                quote_qualified(engine, schema, name)
            })
        }
        MaintenanceScope::Database => None,
    }
}

/// Builds the exact SQL statement for a maintenance operation, or explains what is missing.
pub fn build_maintenance_sql(
    engine: EngineKind,
    op: MaintenanceOp,
    scope: &MaintenanceScope,
    database: &str,
) -> Result<String, String> {
    let Some(dialect) = dashboard_dialect(engine).as_supported() else {
        return Err(trf!("{operation} is not supported on this engine.", operation = op.label()));
    };
    if !dialect.available_ops().contains(&op) {
        return Err(trf!("{operation} is not supported on this engine.", operation = op.label()));
    }
    dialect.build_maintenance_sql(op, scope, database)
}

/// The lines to show for the output of a maintenance operation.
pub fn format_maintenance_output(
    engine: EngineKind,
    op: MaintenanceOp,
    result: &QueryResult,
) -> Vec<String> {
    dashboard_dialect(engine)
        .as_supported()
        .map_or_else(Vec::new, |d| d.format_output(op, result))
}

/// The title and the lines for the answer to a command that runs in the background. The answer of a
/// single server is the title. `lines`: from [`format_maintenance_output`].
pub fn background_reply(lines: Vec<String>) -> (String, Vec<String>) {
    match lines.len() {
        0 | 1 => (lines.concat(), Vec::new()),
        nodes => (trf!("{nodes} nodes answered", nodes = nodes), lines),
    }
}

/// Checks whether a maintenance operation is permitted under `access`.
pub fn check_maintenance_access(access: AccessMode, op: MaintenanceOp) -> Result<(), &'static str> {
    if access == AccessMode::ReadOnly && !op.is_read_only() {
        return Err(tr("Connection is read-only; mutating maintenance operations are disabled."));
    }
    Ok(())
}

// ---------------------------------------------------------------- formatting

/// Formats a query/session duration in seconds for compact table display.
pub fn format_duration(secs: Option<f64>) -> String {
    let Some(s) = secs else {
        return "—".into();
    };
    if s < 1.0 {
        format!("{} ms", (s * 1000.0).round() as u64)
    } else if s < 60.0 {
        format!("{s:.1} s")
    } else if s < 3600.0 {
        let total = s.round() as u64;
        format!("{}m {:02}s", total / 60, total % 60)
    } else {
        let total = s.round() as u64;
        format!("{}h {:02}m", total / 3600, (total % 3600) / 60)
    }
}

/// Formats server uptime in seconds into a compact summary string.
pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

/// Formats a byte count using binary units (B, KiB, MiB, GiB, TiB).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut val = bytes as f64;
    let mut unit = 0;
    while val >= 1024.0 && unit + 1 < UNITS.len() {
        val /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.1} {}", UNITS[unit])
    }
}

/// Collapses whitespace in a SQL snippet to a single preview line capped at `max_chars`.
pub fn preview_sql(sql: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_ws = true;
    let mut count = 0usize;
    for ch in sql.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                if count >= max_chars {
                    out.push('…');
                    return out;
                }
                out.push(' ');
                count += 1;
                prev_ws = true;
            }
        } else {
            if count >= max_chars {
                out.push('…');
                return out;
            }
            out.push(ch);
            count += 1;
            prev_ws = false;
        }
    }
    out.trim_end().to_string()
}

/// One database role (PostgreSQL) or user account (`'user'@'host'` on MySQL/MariaDB).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerRole {
    pub name: String,
    pub host: Option<String>,
    pub can_login: bool,
    pub is_superuser: bool,
    pub can_create_db: bool,
    pub can_create_role: bool,
    pub connection_limit: Option<i64>,
    /// On how many nodes of a cluster this user does not exist.
    pub missing_on: usize,
}

impl ServerRole {
    pub fn display_label(&self) -> String {
        match &self.host {
            Some(h) => format!("'{}'@'{}'", self.name, h),
            None => self.name.clone(),
        }
    }

    pub fn key(&self) -> String {
        match &self.host {
            Some(h) => format!("{}@{h}", self.name),
            None => self.name.clone(),
        }
    }
}

/// Read-only query listing database roles / users for `engine`.
pub fn roles_query(engine: EngineKind) -> Option<&'static str> {
    dashboard_dialect(engine).as_supported()?.roles_query()
}

/// Optional fallback read-only query listing users/roles if [`roles_query`] fails (e.g.
/// when a MongoDB user lacks cluster-wide `viewUser` privilege on `admin`).
pub fn fallback_roles_query(engine: EngineKind) -> Option<&'static str> {
    dashboard_dialect(engine)
        .as_supported()?
        .fallback_roles_query()
}

/// The text for an error from [`roles_query`] or [`role_grants_query`].
pub fn users_error(engine: EngineKind, error: String) -> String {
    match dashboard_dialect(engine).as_supported() {
        Some(d) => d.users_error(error),
        None => error,
    }
}

pub(super) fn parse_roles_with_default_login(
    result: &QueryResult,
    default_can_login: bool,
) -> Vec<ServerRole> {
    let idx = |name: &str| {
        result
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    };
    let i_name = idx("name");
    let i_host = idx("host");
    let i_login = idx("can_login");
    let i_super = idx("is_superuser");
    let i_cdb = idx("can_create_db");
    let i_crole = idx("can_create_role");
    let i_limit = idx("conn_limit");

    result
        .rows
        .iter()
        .filter_map(|row| {
            let name = i_name.and_then(|i| row.get(i)).map(val_text)?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let host = i_host
                .and_then(|i| row.get(i))
                .map(val_text)
                .filter(|s| !s.is_empty());
            let can_login = i_login.map(|i| val_bool(row, i)).unwrap_or(default_can_login);
            let is_superuser = i_super.is_some_and(|i| val_bool(row, i));
            let can_create_db = i_cdb.is_some_and(|i| val_bool(row, i));
            let can_create_role = i_crole.is_some_and(|i| val_bool(row, i));
            let connection_limit = i_limit.and_then(|i| val_i64(row, i));
            Some(ServerRole {
                name,
                host,
                can_login,
                is_superuser,
                can_create_db,
                can_create_role,
                connection_limit,
                missing_on: 0,
            })
        })
        .collect()
}

/// Parses [`roles_query`] output into [`ServerRole`] entries.
pub fn parse_roles(engine: EngineKind, result: &QueryResult) -> Vec<ServerRole> {
    dashboard_dialect(engine)
        .as_supported()
        .map_or_else(Vec::new, |d| d.parse_roles(result))
}

pub(super) fn quote_sql_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Read-only query listing existing grants for `role` within `database`.
pub fn role_grants_query(engine: EngineKind, role: &ServerRole, database: &str) -> Option<String> {
    dashboard_dialect(engine)
        .as_supported()?
        .role_grants_query_for_db(role, database)
}

pub(super) fn default_parse_role_grants(result: &QueryResult) -> Vec<String> {
    result
        .rows
        .iter()
        .filter_map(|row| row.first().map(val_text).filter(|s| !s.trim().is_empty()))
        .collect()
}

/// Parses [`role_grants_query`] output into human-readable grant lines.
pub fn parse_role_grants(engine: EngineKind, result: &QueryResult) -> Vec<String> {
    dashboard_dialect(engine)
        .as_supported()
        .map_or_else(|| default_parse_role_grants(result), |d| d.parse_role_grants(result))
}

/// Whether to grant or revoke privileges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantAction {
    Grant,
    Revoke,
}

impl GrantAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Grant => "GRANT",
            Self::Revoke => "REVOKE",
        }
    }
}

/// Target scope of a prepared GRANT / REVOKE statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantScopeKind {
    Database,
    Table,
    Columns,
}

impl GrantScopeKind {
    pub const ALL: [Self; 3] = [Self::Database, Self::Table, Self::Columns];

    pub fn label(self) -> &'static str {
        match self {
            Self::Database => tr("Database"),
            Self::Table => tr("Table"),
            Self::Columns => tr("Columns"),
        }
    }
}

/// Individual SQL privilege offered in the Users & Roles builder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Privilege {
    All,
    Select,
    Insert,
    Update,
    Delete,
    References,
    Create,
    Connect,
    MongoRead,
    MongoReadWrite,
    MongoDbAdmin,
    MongoUserAdmin,
    MongoDbOwner,
    RedisRead,
    RedisWrite,
    RedisAdmin,
    RedisDangerous,
}

impl Privilege {
    pub fn sql_keyword(self) -> &'static str {
        match self {
            Self::All => "ALL PRIVILEGES",
            Self::Select => "SELECT",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
            Self::References => "REFERENCES",
            Self::Create => "CREATE",
            Self::Connect => "CONNECT",
            Self::MongoRead => "read",
            Self::MongoReadWrite => "readWrite",
            Self::MongoDbAdmin => "dbAdmin",
            Self::MongoUserAdmin => "userAdmin",
            Self::MongoDbOwner => "dbOwner",
            Self::RedisRead => "@read",
            Self::RedisWrite => "@write",
            Self::RedisAdmin => "@admin",
            Self::RedisDangerous => "@dangerous",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "ALL",
            other => other.sql_keyword(),
        }
    }
}

pub(super) const TABLE_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
    Privilege::Update,
    Privilege::Delete,
    Privilege::References,
];

pub(super) const COLUMN_PRIVILEGES: &[Privilege] = &[
    Privilege::Select,
    Privilege::Insert,
    Privilege::Update,
    Privilege::References,
];

/// Privileges valid for `(engine, scope)`.
pub fn available_privileges(engine: EngineKind, scope: GrantScopeKind) -> &'static [Privilege] {
    dashboard_dialect(engine)
        .as_supported()
        .map_or(&[], |d| d.available_privileges(scope))
}

/// Retains only privileges valid for `(engine, scope)`, defaulting to the first valid privilege
/// when pruning empties the list so switching scopes never leaves stale invisible selections.
pub fn prune_privileges_for_scope(
    engine: EngineKind,
    scope: GrantScopeKind,
    current: &[Privilege],
) -> Vec<Privilege> {
    let valid = available_privileges(engine, scope);
    let mut kept: Vec<Privilege> = current
        .iter()
        .copied()
        .filter(|p| valid.contains(p))
        .collect();
    if kept.is_empty()
        && let Some(&first) = valid.first()
    {
        kept.push(first);
    }
    kept
}

/// Checks whether GRANT/REVOKE execution is allowed for `access`.
pub fn check_grant_access(access: AccessMode) -> Result<(), &'static str> {
    if access == AccessMode::ReadOnly {
        return Err(tr("Connection is read-only; modifying user privileges is disabled."));
    }
    Ok(())
}

/// Asks the server which user Manta is connected as.
pub fn connected_user_query(engine: EngineKind) -> Option<&'static str> {
    dashboard_dialect(engine).as_supported()?.connected_user_query()
}

/// The user in the reply to [`connected_user_query`], written as [`ServerRole::name`].
pub fn parse_connected_user(engine: EngineKind, result: &QueryResult) -> Option<String> {
    dashboard_dialect(engine).as_supported()?.parse_connected_user(result)
}

/// Finds out if `role` still exists, where [`build_grant_sql`] would create a missing one.
pub fn role_check_query(engine: EngineKind, role: &ServerRole) -> Option<String> {
    dashboard_dialect(engine).as_supported()?.role_check_query(role)
}

/// Reads the reply to [`role_check_query`].
pub fn role_exists(engine: EngineKind, result: &QueryResult) -> bool {
    dashboard_dialect(engine).as_supported().is_none_or(|d| d.role_exists(result))
}

/// Why nothing was changed, if [`role_exists`] is `false` for `result`.
pub fn missing_role_text(engine: EngineKind, name: &str, result: &QueryResult) -> String {
    let nodes = dashboard_dialect(engine)
        .as_supported()
        .map_or_else(Vec::new, |d| d.role_missing_on(result));
    match nodes.is_empty() {
        true => trf!("{name} no longer exists. Nothing was changed.", name = name),
        false => trf!("{name} does not exist on {nodes}, and the change would create it there. Nothing was \
             changed.", name = name, nodes = nodes.join(", ")),
    }
}

/// Whether a grant or revoke can change what [`parse_roles`] returns.
pub fn grants_change_roles(engine: EngineKind) -> bool {
    dashboard_dialect(engine).as_supported().is_some_and(|d| d.grants_change_roles())
}

/// What to know about every change that [`build_grant_sql`] makes.
pub fn grant_note(engine: EngineKind) -> Option<&'static str> {
    dashboard_dialect(engine).as_supported()?.grant_note()
}

/// Why this change could shut Manta out. `connected_user` is `None` if it is not known.
pub fn grant_warning(
    engine: EngineKind,
    action: GrantAction,
    role: &ServerRole,
    connected_user: Option<&str>,
) -> Option<String> {
    dashboard_dialect(engine).as_supported()?.grant_warning(action, role, connected_user)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_grant_sql_with(
    engine: EngineKind,
    valid: &[Privilege],
    action: GrantAction,
    scope: GrantScopeKind,
    columns_csv: &str,
    privileges: &[Privilege],
    build_target: impl FnOnce() -> Result<String, String>,
    build_principal: impl FnOnce() -> String,
) -> Result<String, String> {
    let chosen: Vec<Privilege> = privileges
        .iter()
        .copied()
        .filter(|p| valid.contains(p))
        .collect();
    if chosen.is_empty() {
        return Err(tr("Select at least one privilege.").into());
    }

    let priv_list = if chosen.contains(&Privilege::All) && scope != GrantScopeKind::Columns {
        "ALL PRIVILEGES".to_string()
    } else if scope == GrantScopeKind::Columns {
        let cols: Vec<String> = columns_csv
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(|c| quote_ident(engine, c))
            .collect();
        if cols.is_empty() {
            return Err(tr("Enter one or more comma-separated column names.").into());
        }
        let cols_joined = cols.join(", ");
        chosen
            .iter()
            .map(|p| format!("{} ({cols_joined})", p.sql_keyword()))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        chosen
            .iter()
            .map(|p| p.sql_keyword())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let target = build_target()?;
    let principal = build_principal();

    let (verb, prep) = match action {
        GrantAction::Grant => ("GRANT", "TO"),
        GrantAction::Revoke => ("REVOKE", "FROM"),
    };
    Ok(format!("{verb} {priv_list} ON {target} {prep} {principal};"))
}

/// Builds a quoted GRANT or REVOKE statement for `role` across Database, Table, or Column scope.
#[allow(clippy::too_many_arguments)]
pub fn build_grant_sql(
    engine: EngineKind,
    action: GrantAction,
    role: &ServerRole,
    scope: GrantScopeKind,
    database: &str,
    table: Option<&str>,
    columns_csv: &str,
    privileges: &[Privilege],
) -> Result<String, String> {
    let Some(dialect) = dashboard_dialect(engine).as_supported() else {
        return Err(trf!("Users & Roles is not supported for {engine}.", engine = format!("{:?}", engine)));
    };
    if !dialect.supports_users_roles() {
        return Err(trf!("Users & Roles is not supported for {engine}.", engine = format!("{:?}", engine)));
    }
    dialect.build_grant_sql(
        action,
        role,
        scope,
        database,
        table,
        columns_csv,
        privileges,
    )
}

fn val_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Text(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Json(j) => j.to_string(),
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_action_goes_only_to_the_driver_that_gave_the_list() {
        use manta_core::connection::{ConnectionConfig, EnvTag};
        let open = async || {
            let mut config = ConnectionConfig::new("c", EngineKind::Sqlite, EnvTag::Local);
            config.file_path = Some(":memory:".into());
            let secrets = Default::default();
            let driver = manta_drivers::sqlite::SqliteDriver::connect(&config, &secrets).await;
            let driver: Arc<dyn DriverAdapter> = Arc::new(driver.unwrap());
            driver
        };
        let (first, second) = (open().await, open().await);
        let source = SessionSource::new(&first, "main");
        source.check(&first, "main").await.unwrap();
        drop(first);
        let error = source.check(&second, "main").await.unwrap_err();
        assert!(error.to_string().contains("Nothing was sent"), "{error}");
    }

    #[test]
    fn a_long_session_list_says_that_it_is_cut() {
        assert_eq!(sessions_note(MAX_LISTED_SESSIONS), None);
        assert!(sessions_note(3412).unwrap().contains("200 of 3412"));

        let session = |node: Option<&str>| ServerSession {
            node: node.map(String::from),
            ..parse_sessions(
                EngineKind::Redis,
                &QueryResult { rows: vec![vec![Value::Text("id=1".into())]], ..Default::default() },
            )
            .remove(0)
        };
        let cut = |nodes: &[(Option<&str>, usize)]| {
            let all: Vec<ServerSession> =
                nodes.iter().flat_map(|(node, n)| vec![session(*node); *n]).collect();
            let mut shown = all.iter().collect::<Vec<_>>();
            let note = cut_sessions(&mut shown);
            let counts: Vec<usize> = nodes
                .iter()
                .map(|(node, _)| shown.iter().filter(|s| s.node.as_deref() == *node).count())
                .collect();
            (counts, note)
        };
        assert_eq!(cut(&[(None, 3412)]), (vec![200], sessions_note(3412)));
        assert_eq!(cut(&[(Some("a"), 100), (Some("b"), 100)]), (vec![100, 100], None));
        // Each node of a cluster stays in the list.
        let (counts, note) = cut(&[(Some("a"), 900), (Some("b"), 30), (Some("c"), 300)]);
        assert_eq!(counts, [66, 30, 66]);
        assert!(note.unwrap().starts_with("162 of 1230 sessions are listed, up to 66 of each"));
    }

    #[test]
    fn default_sub_tab_matches_engine_capabilities() {
        assert_eq!(default_sub_tab(EngineKind::Postgres), DashboardSubTab::Sessions);
        assert_eq!(default_sub_tab(EngineKind::MySql), DashboardSubTab::Sessions);
        assert_eq!(default_sub_tab(EngineKind::MariaDb), DashboardSubTab::Sessions);
        assert_eq!(default_sub_tab(EngineKind::Sqlite), DashboardSubTab::Maintenance);
        assert_eq!(default_sub_tab(EngineKind::DuckDb), DashboardSubTab::Maintenance);
    }

    #[test]
    fn session_action_sql_and_safety_guards() {
        assert_eq!(
            build_session_action_sql(EngineKind::Postgres, SessionAction::CancelQuery, "42"),
            Some("SELECT pg_cancel_backend(42);".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::Postgres, SessionAction::TerminateSession, "42"),
            Some("SELECT pg_terminate_backend(42);".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::MySql, SessionAction::CancelQuery, "99"),
            Some("KILL QUERY 99;".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::MariaDb, SessionAction::TerminateSession, "99"),
            Some("KILL 99;".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::Postgres, SessionAction::CancelQuery, "0"),
            None
        );
        assert_eq!(
            build_session_action_sql(EngineKind::Sqlite, SessionAction::CancelQuery, "1"),
            None
        );

        assert!(check_session_action(AccessMode::ReadOnly, false).is_err());
        assert!(check_session_action(AccessMode::ApprovalRequired, true).is_err());
        assert!(check_session_action(AccessMode::ApprovalRequired, false).is_ok());
    }

    #[test]
    fn parse_pg_sessions_metrics_and_filter() {
        let res = QueryResult {
            rows: vec![
                vec![
                    Value::Int(101),
                    Value::Text("app".into()),
                    Value::Text("orders".into()),
                    Value::Text("active".into()),
                    Value::Text("client backend".into()),
                    Value::Float(12.4),
                    Value::Text("Lock:relation".into()),
                    Value::Text("10.0.0.5".into()),
                    Value::Text("SELECT * FROM orders".into()),
                    Value::Bool(false),
                ],
                vec![
                    Value::Int(102),
                    Value::Text("manta".into()),
                    Value::Text("orders".into()),
                    Value::Text("idle".into()),
                    Value::Text("client backend".into()),
                    Value::Float(0.2),
                    Value::Text("".into()),
                    Value::Text("127.0.0.1".into()),
                    Value::Text("SELECT 1".into()),
                    Value::Bool(true),
                ],
            ],
            ..Default::default()
        };
        let sessions = parse_sessions(EngineKind::Postgres, &res);
        assert_eq!(sessions.len(), 2);
        assert!(sessions[0].is_active && !sessions[0].is_self);
        assert_eq!(sessions[0].wait_event.as_deref(), Some("Lock:relation"));
        assert!(!sessions[1].is_active && sessions[1].is_self);
        assert_eq!(sessions[1].wait_event, None);

        assert_eq!(filter_sessions(&sessions, true, "").len(), 1);
        assert_eq!(filter_sessions(&sessions, false, "orders").len(), 2);
        assert_eq!(filter_sessions(&sessions, false, "10.0.0.5").len(), 1);

        let metrics_res = QueryResult {
            rows: vec![vec![
                Value::Int(100),
                Value::Int(90_000),
                Value::Int(20 * 1024 * 1024),
                Value::Float(99.4),
                Value::Text("16.3".into()),
            ]],
            ..Default::default()
        };
        let m = parse_metrics(EngineKind::Postgres, &sessions, Some(&metrics_res), None);
        assert_eq!(m.active_connections, 1);
        assert_eq!(m.total_connections, 2);
        assert_eq!(m.max_connections, Some(100));
        assert_eq!(m.uptime_secs, Some(90_000));
        assert_eq!(m.server_version.as_deref(), Some("16.3"));
        assert_eq!(
            m.extra,
            vec![
                ("DB size".into(), "20.0 MiB".into()),
                ("Cache hit".into(), "99.4%".into()),
            ]
        );
    }

    #[test]
    fn parse_mysql_sessions_and_metrics() {
        let res = QueryResult {
            rows: vec![
                vec![
                    Value::Int(7),
                    Value::Text("root".into()),
                    Value::Text("shop".into()),
                    Value::Text("Sending data".into()),
                    Value::Text("Query".into()),
                    Value::Float(3.0),
                    Value::Text("127.0.0.1:50000".into()),
                    Value::Text("SELECT count(*) FROM items".into()),
                    Value::Int(0),
                ],
                vec![
                    Value::Int(8),
                    Value::Text("root".into()),
                    Value::Text("shop".into()),
                    Value::Text("".into()),
                    Value::Text("Sleep".into()),
                    Value::Float(50.0),
                    Value::Text("127.0.0.1:50001".into()),
                    Value::Text("".into()),
                    Value::Int(1),
                ],
            ],
            ..Default::default()
        };
        let sessions = parse_sessions(EngineKind::MySql, &res);
        assert_eq!(sessions.len(), 2);
        assert!(sessions[0].is_active && !sessions[0].is_self);
        assert!(!sessions[1].is_active && sessions[1].is_self);

        let primary = QueryResult {
            rows: vec![vec![Value::Int(151), Value::Text("8.4.0".into())]],
            ..Default::default()
        };
        let status = QueryResult {
            rows: vec![
                vec![Value::Text("Uptime".into()), Value::Text("3660".into())],
                vec![Value::Text("Slow_queries".into()), Value::Text("4".into())],
            ],
            ..Default::default()
        };
        let m = parse_metrics(
            EngineKind::MySql,
            &sessions,
            Some(&primary),
            Some(&status),
        );
        assert_eq!(m.max_connections, Some(151));
        assert_eq!(m.uptime_secs, Some(3660));
        assert_eq!(m.extra, vec![("Slow queries".into(), "4".into())]);
    }

    #[test]
    fn maintenance_sql_quoting_and_access_checks() {
        assert_eq!(
            build_maintenance_sql(
                EngineKind::Postgres,
                MaintenanceOp::VacuumAnalyze,
                &MaintenanceScope::Table("public.my\"table".into()),
                "app",
            )
            .unwrap(),
            r#"VACUUM ANALYZE "public"."my""table";"#
        );
        assert_eq!(
            build_maintenance_sql(
                EngineKind::Postgres,
                MaintenanceOp::Reindex,
                &MaintenanceScope::Database,
                "prod-db",
            )
            .unwrap(),
            r#"REINDEX DATABASE "prod-db";"#
        );
        assert_eq!(
            build_maintenance_sql(
                EngineKind::MySql,
                MaintenanceOp::OptimizeTable,
                &MaintenanceScope::Table("orders".into()),
                "shop",
            )
            .unwrap(),
            "OPTIMIZE TABLE `orders`;"
        );
        assert!(
            build_maintenance_sql(
                EngineKind::MySql,
                MaintenanceOp::OptimizeTable,
                &MaintenanceScope::Database,
                "shop",
            )
            .is_err()
        );
        assert_eq!(
            build_maintenance_sql(
                EngineKind::Sqlite,
                MaintenanceOp::IntegrityCheck,
                &MaintenanceScope::Database,
                "main",
            )
            .unwrap(),
            "PRAGMA integrity_check;"
        );
        assert_eq!(
            build_maintenance_sql(
                EngineKind::DuckDb,
                MaintenanceOp::Checkpoint,
                &MaintenanceScope::Database,
                "main",
            )
            .unwrap(),
            "CHECKPOINT;"
        );

        assert!(check_maintenance_access(AccessMode::ReadOnly, MaintenanceOp::Vacuum).is_err());
        assert!(
            check_maintenance_access(AccessMode::ReadOnly, MaintenanceOp::IntegrityCheck).is_ok()
        );
    }

    #[test]
    fn formatting_helpers() {
        assert_eq!(format_duration(None), "—");
        assert_eq!(format_duration(Some(0.25)), "250 ms");
        assert_eq!(format_duration(Some(12.34)), "12.3 s");
        assert_eq!(format_duration(Some(125.0)), "2m 05s");
        assert_eq!(format_duration(Some(3720.0)), "1h 02m");
        assert_eq!(format_uptime(90_000), "1d 1h");
        assert_eq!(format_uptime(3660), "1h 1m");
        assert_eq!(format_uptime(120), "2m");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(preview_sql("SELECT  *\n  FROM   users", 100), "SELECT * FROM users");
        assert_eq!(preview_sql("SELECT * FROM users", 6), "SELECT…");
    }

    #[test]
    fn users_roles_sql_builders_and_guards() {
        let pg_role = ServerRole {
            name: "ana\"lyst".into(),
            host: None,
            can_login: true,
            is_superuser: false,
            can_create_db: false,
            can_create_role: false,
            connection_limit: Some(-1),
            missing_on: 0,
        };
        let col_grant = build_grant_sql(
            EngineKind::Postgres,
            GrantAction::Grant,
            &pg_role,
            GrantScopeKind::Columns,
            "app",
            Some("public.users"),
            "email, full_name",
            &[Privilege::Select, Privilege::Update],
        )
        .unwrap();
        assert_eq!(
            col_grant,
            r#"GRANT SELECT ("email", "full_name"), UPDATE ("email", "full_name") ON TABLE "public"."users" TO "ana""lyst";"#
        );

        let my_role = ServerRole {
            name: "o'brien".into(),
            host: Some("10.0.%".into()),
            can_login: true,
            is_superuser: false,
            can_create_db: false,
            can_create_role: false,
            connection_limit: None,
            missing_on: 0,
        };
        let my_revoke = build_grant_sql(
            EngineKind::MySql,
            GrantAction::Revoke,
            &my_role,
            GrantScopeKind::Table,
            "shop",
            Some("orders"),
            "",
            &[Privilege::Select, Privilege::Delete],
        )
        .unwrap();
        assert_eq!(
            my_revoke,
            "REVOKE SELECT, DELETE ON `shop`.`orders` FROM 'o''brien'@'10.0.%';"
        );

        // Missing column names or empty privilege list errors cleanly.
        assert!(
            build_grant_sql(
                EngineKind::Postgres,
                GrantAction::Grant,
                &pg_role,
                GrantScopeKind::Columns,
                "app",
                Some("users"),
                " , ",
                &[Privilege::Select],
            )
            .is_err()
        );
        assert!(
            build_grant_sql(
                EngineKind::Postgres,
                GrantAction::Grant,
                &pg_role,
                GrantScopeKind::Database,
                "app",
                None,
                "",
                &[],
            )
            .is_err()
        );
        assert!(check_grant_access(AccessMode::ReadOnly).is_err());
        assert!(check_grant_access(AccessMode::AutoApprove).is_ok());
    }

    #[test]
    fn build_session_action_sql_accepts_numeric_and_string_ids_and_rejects_empty() {
        assert_eq!(
            build_session_action_sql(EngineKind::Postgres, SessionAction::CancelQuery, "42"),
            Some("SELECT pg_cancel_backend(42);".into())
        );
        assert_eq!(
            build_session_action_sql(
                EngineKind::Postgres,
                SessionAction::TerminateSession,
                " 42 "
            ),
            Some("SELECT pg_terminate_backend(42);".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::MySql, SessionAction::CancelQuery, "99"),
            Some("KILL QUERY 99;".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::MariaDb, SessionAction::TerminateSession, "99"),
            Some("KILL 99;".into())
        );
        for bad in ["", "   ", "0", "-1", "job_123", "42; DROP TABLE t"] {
            assert_eq!(
                build_session_action_sql(EngineKind::Postgres, SessionAction::CancelQuery, bad),
                None,
                "expected None for Postgres id {bad:?}"
            );
            assert_eq!(
                build_session_action_sql(EngineKind::MySql, SessionAction::CancelQuery, bad),
                None,
                "expected None for MySql id {bad:?}"
            );
        }
        assert_eq!(
            build_session_action_sql(EngineKind::Sqlite, SessionAction::CancelQuery, "1"),
            None
        );

        let session = ServerSession {
            id: "job-abc-123".into(),
            user: "analyst".into(),
            database: "analytics".into(),
            state: "RUNNING".into(),
            command: "QUERY".into(),
            duration_secs: Some(1.5),
            wait_event: None,
            client_addr: None,
            query: "SELECT 1".into(),
            is_self: false,
            is_active: true,
            node: None,
        };
        assert_eq!(filter_sessions(&[session], false, "JOB-ABC").len(), 1);
    }

    #[test]
    fn prune_privileges_for_scope_drops_table_only_privileges_on_database_scope() {
        let pruned = prune_privileges_for_scope(
            EngineKind::Postgres,
            GrantScopeKind::Database,
            &[Privilege::Select],
        );
        assert!(!pruned.contains(&Privilege::Select));
        assert_eq!(pruned, vec![Privilege::All]);
    }
}
