//! GPUI-free domain logic for the Server Dashboard & Maintenance tab:
//! dialect SQL builders, session/metric parsers, filters, safety checks, and formatters.

use crate::grid::split_object_ref;
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{QueryResult, Value};
use manta_drivers::sql_util::{quote_ident, quote_qualified};

/// Sub-tab inside a Server Dashboard workspace tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DashboardSubTab {
    Sessions,
    Maintenance,
}

/// Returns true when the engine exposes live server sessions and metrics.
pub fn supports_sessions(engine: EngineKind) -> bool {
    matches!(
        engine,
        EngineKind::Postgres | EngineKind::MySql | EngineKind::MariaDb
    )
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
    pub id: i64,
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
            Self::CancelQuery => "Cancel query",
            Self::TerminateSession => "Terminate session",
        }
    }

    pub fn verb(self) -> &'static str {
        match self {
            Self::CancelQuery => "Cancel",
            Self::TerminateSession => "Terminate",
        }
    }
}

/// Builds the SQL statement to cancel a running query or terminate a session by numeric ID.
/// Returns `None` for engines without session controls or non-positive IDs.
pub fn build_session_action_sql(
    engine: EngineKind,
    action: SessionAction,
    id: i64,
) -> Option<String> {
    if id <= 0 {
        return None;
    }
    match (engine, action) {
        (EngineKind::Postgres, SessionAction::CancelQuery) => {
            Some(format!("SELECT pg_cancel_backend({id});"))
        }
        (EngineKind::Postgres, SessionAction::TerminateSession) => {
            Some(format!("SELECT pg_terminate_backend({id});"))
        }
        (EngineKind::MySql | EngineKind::MariaDb, SessionAction::CancelQuery) => {
            Some(format!("KILL QUERY {id};"))
        }
        (EngineKind::MySql | EngineKind::MariaDb, SessionAction::TerminateSession) => {
            Some(format!("KILL {id};"))
        }
        _ => None,
    }
}

/// Checks whether a session action may run given the connection's `AccessMode` and `is_self`.
pub fn check_session_action(access: AccessMode, is_self: bool) -> Result<(), &'static str> {
    if access == AccessMode::ReadOnly {
        return Err("Connection is read-only; cancelling or terminating sessions is disabled.");
    }
    if is_self {
        return Err("Cannot cancel or terminate Manta's own inspection session.");
    }
    Ok(())
}

/// Returns the read-only SQL query listing sessions for `engine`.
pub fn sessions_query(engine: EngineKind) -> Option<&'static str> {
    match engine {
        EngineKind::Postgres => Some(
            "SELECT \
                pid::bigint AS id, \
                COALESCE(usename, '') AS username, \
                COALESCE(datname, '') AS database_name, \
                COALESCE(state, '') AS state, \
                COALESCE(backend_type, '') AS command, \
                EXTRACT(EPOCH FROM (clock_timestamp() - COALESCE(query_start, state_change, backend_start)))::double precision AS duration_secs, \
                COALESCE(wait_event_type || ':' || wait_event, '') AS wait_event, \
                COALESCE(host(client_addr), '') AS client_addr, \
                COALESCE(query, '') AS query, \
                (pid = pg_backend_pid()) AS is_self \
             FROM pg_stat_activity \
             ORDER BY (COALESCE(state, '') = 'active') DESC, duration_secs DESC NULLS LAST, pid ASC \
             LIMIT 200",
        ),
        EngineKind::MySql | EngineKind::MariaDb => Some(
            "SELECT \
                ID AS id, \
                COALESCE(USER, '') AS username, \
                COALESCE(DB, '') AS database_name, \
                COALESCE(STATE, '') AS state, \
                COALESCE(COMMAND, '') AS command, \
                CAST(TIME AS DOUBLE) AS duration_secs, \
                COALESCE(HOST, '') AS client_addr, \
                COALESCE(INFO, '') AS query, \
                (ID = CONNECTION_ID()) AS is_self \
             FROM information_schema.PROCESSLIST \
             ORDER BY (COALESCE(COMMAND, '') NOT IN ('Sleep', 'Daemon')) DESC, TIME DESC, ID ASC \
             LIMIT 200",
        ),
        _ => None,
    }
}

/// Returns the primary read-only SQL query fetching server metrics for `engine`.
pub fn metrics_query(engine: EngineKind) -> Option<&'static str> {
    match engine {
        EngineKind::Postgres => Some(
            "SELECT \
                current_setting('max_connections')::bigint AS max_connections, \
                EXTRACT(EPOCH FROM (clock_timestamp() - pg_postmaster_start_time()))::bigint AS uptime_secs, \
                pg_database_size(current_database())::bigint AS db_size_bytes, \
                COALESCE(ROUND(100.0 * blks_hit / NULLIF(blks_hit + blks_read, 0), 1)::double precision, 100.0) AS cache_hit_pct, \
                COALESCE(current_setting('server_version'), '') AS server_version \
             FROM pg_stat_database \
             WHERE datname = current_database()",
        ),
        EngineKind::MySql | EngineKind::MariaDb => Some(
            "SELECT CAST(@@global.max_connections AS SIGNED) AS max_connections, \
                    @@version AS server_version",
        ),
        _ => None,
    }
}

/// Optional best-effort status query for MySQL/MariaDB (uptime, slow queries, questions).
/// May fail when `performance_schema` is disabled or privileges are restricted; callers ignore errors.
pub fn optional_status_query(engine: EngineKind) -> Option<&'static str> {
    match engine {
        EngineKind::MySql => Some(
            "SELECT VARIABLE_NAME, VARIABLE_VALUE \
             FROM performance_schema.global_status \
             WHERE VARIABLE_NAME IN ('Uptime', 'Slow_queries', 'Questions')",
        ),
        EngineKind::MariaDb => Some(
            "SELECT VARIABLE_NAME, VARIABLE_VALUE \
             FROM information_schema.GLOBAL_STATUS \
             WHERE VARIABLE_NAME IN ('Uptime', 'Slow_queries', 'Questions')",
        ),
        _ => None,
    }
}

fn val_str(row: &[Value], idx: usize) -> String {
    match row.get(idx) {
        Some(Value::Text(s)) => s.clone(),
        Some(Value::Int(i)) => i.to_string(),
        Some(Value::Float(f)) => f.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
        _ => String::new(),
    }
}

fn val_non_empty_str(row: &[Value], idx: usize) -> Option<String> {
    let s = val_str(row, idx);
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn val_i64(row: &[Value], idx: usize) -> Option<i64> {
    match row.get(idx) {
        Some(Value::Int(i)) => Some(*i),
        Some(Value::Float(f)) if f.is_finite() => Some(*f as i64),
        Some(Value::Text(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn val_u64(row: &[Value], idx: usize) -> Option<u64> {
    val_i64(row, idx).and_then(|v| u64::try_from(v).ok())
}

fn val_f64(row: &[Value], idx: usize) -> Option<f64> {
    match row.get(idx) {
        Some(Value::Float(f)) if f.is_finite() => Some(*f),
        Some(Value::Int(i)) => Some(*i as f64),
        Some(Value::Text(s)) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn val_bool(row: &[Value], idx: usize) -> bool {
    match row.get(idx) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Int(i)) => *i != 0,
        Some(Value::Text(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "t" | "1"),
        _ => false,
    }
}

/// Parses rows returned by [`sessions_query`] for `engine`.
pub fn parse_sessions(engine: EngineKind, result: &QueryResult) -> Vec<ServerSession> {
    match engine {
        EngineKind::Postgres => result
            .rows
            .iter()
            .filter_map(|row| {
                let id = val_i64(row, 0)?;
                let state = val_str(row, 3);
                let is_active = state.eq_ignore_ascii_case("active");
                Some(ServerSession {
                    id,
                    user: val_str(row, 1),
                    database: val_str(row, 2),
                    state,
                    command: val_str(row, 4),
                    duration_secs: val_f64(row, 5).map(|d| d.max(0.0)),
                    wait_event: val_non_empty_str(row, 6),
                    client_addr: val_non_empty_str(row, 7),
                    query: val_str(row, 8),
                    is_self: val_bool(row, 9),
                    is_active,
                })
            })
            .collect(),
        EngineKind::MySql | EngineKind::MariaDb => result
            .rows
            .iter()
            .filter_map(|row| {
                let id = val_i64(row, 0)?;
                let command = val_str(row, 4);
                let is_active = !command.eq_ignore_ascii_case("sleep")
                    && !command.eq_ignore_ascii_case("daemon");
                Some(ServerSession {
                    id,
                    user: val_str(row, 1),
                    database: val_str(row, 2),
                    state: val_str(row, 3),
                    command,
                    duration_secs: val_f64(row, 5).map(|d| d.max(0.0)),
                    wait_event: None,
                    client_addr: val_non_empty_str(row, 6),
                    query: val_str(row, 7),
                    is_self: val_bool(row, 8),
                    is_active,
                })
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Parses server metrics from [`metrics_query`], optional [`optional_status_query`], and the
/// parsed session list (used to compute active & total connection counts).
pub fn parse_metrics(
    engine: EngineKind,
    sessions: &[ServerSession],
    primary: Option<&QueryResult>,
    status: Option<&QueryResult>,
) -> ServerMetrics {
    let mut metrics = ServerMetrics {
        active_connections: sessions.iter().filter(|s| s.is_active).count() as u64,
        total_connections: sessions.len() as u64,
        ..Default::default()
    };

    let Some(row) = primary.and_then(|r| r.rows.first()) else {
        return metrics;
    };

    match engine {
        EngineKind::Postgres => {
            metrics.max_connections = val_u64(row, 0);
            metrics.uptime_secs = val_u64(row, 1);
            if let Some(bytes) = val_u64(row, 2) {
                metrics.extra.push(("DB size".into(), format_bytes(bytes)));
            }
            if let Some(pct) = val_f64(row, 3) {
                metrics
                    .extra
                    .push(("Cache hit".into(), format!("{pct:.1}%")));
            }
            metrics.server_version = val_non_empty_str(row, 4);
        }
        EngineKind::MySql | EngineKind::MariaDb => {
            metrics.max_connections = val_u64(row, 0);
            metrics.server_version = val_non_empty_str(row, 1);
            if let Some(st) = status {
                for srow in &st.rows {
                    let name = val_str(srow, 0);
                    let val = val_str(srow, 1);
                    match name.to_ascii_lowercase().as_str() {
                        "uptime" => metrics.uptime_secs = val.trim().parse::<u64>().ok(),
                        "slow_queries" => metrics.extra.push(("Slow queries".into(), val)),
                        "questions" => metrics.extra.push(("Queries".into(), val)),
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
    metrics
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
            s.id.to_string().contains(&needle)
                || s.user.to_ascii_lowercase().contains(&needle)
                || s.database.to_ascii_lowercase().contains(&needle)
                || s.state.to_ascii_lowercase().contains(&needle)
                || s.command.to_ascii_lowercase().contains(&needle)
                || s.query.to_ascii_lowercase().contains(&needle)
                || s.client_addr
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains(&needle))
        })
        .collect()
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
            Self::IntegrityCheck => "Integrity check",
            Self::Checkpoint => "CHECKPOINT",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Vacuum => "Reclaim dead tuple space without blocking normal reads/writes.",
            Self::VacuumAnalyze => "Reclaim dead space and refresh planner statistics in one pass.",
            Self::Analyze => "Collect fresh statistics so the query planner picks better plans.",
            Self::Reindex => "Rebuild indexes to remove bloat or recover corrupted index pages.",
            Self::OptimizeTable => "Reorganize table storage and reclaim unused space.",
            Self::CheckTable => "Verify table and index integrity for errors.",
            Self::IntegrityCheck => "Run read-only PRAGMA integrity_check over the SQLite file.",
            Self::Checkpoint => "Flush the DuckDB write-ahead log into the database file.",
        }
    }

    /// True when the operation is strictly read-only and allowed on Read-Only connections.
    pub fn is_read_only(self) -> bool {
        matches!(self, Self::IntegrityCheck)
    }

    /// Scope capability of `self` on `engine`.
    pub fn scope_kind(self, engine: EngineKind) -> OpScopeKind {
        match (engine, self) {
            (
                EngineKind::Postgres,
                Self::Vacuum | Self::VacuumAnalyze | Self::Analyze | Self::Reindex,
            ) => OpScopeKind::DatabaseOrTable,
            (
                EngineKind::MySql | EngineKind::MariaDb,
                Self::Analyze | Self::OptimizeTable | Self::CheckTable,
            ) => OpScopeKind::TableOnly,
            (EngineKind::Sqlite, Self::Vacuum | Self::Analyze | Self::IntegrityCheck) => {
                OpScopeKind::DatabaseOnly
            }
            (EngineKind::DuckDb, Self::Checkpoint) => OpScopeKind::DatabaseOnly,
            (EngineKind::DuckDb, Self::Vacuum | Self::Analyze) => OpScopeKind::DatabaseOrTable,
            _ => OpScopeKind::DatabaseOnly,
        }
    }
}

/// Ordered list of maintenance operations supported by `engine`.
pub fn available_ops(engine: EngineKind) -> &'static [MaintenanceOp] {
    match engine {
        EngineKind::Postgres => &[
            MaintenanceOp::VacuumAnalyze,
            MaintenanceOp::Vacuum,
            MaintenanceOp::Analyze,
            MaintenanceOp::Reindex,
        ],
        EngineKind::MySql | EngineKind::MariaDb => &[
            MaintenanceOp::Analyze,
            MaintenanceOp::OptimizeTable,
            MaintenanceOp::CheckTable,
        ],
        EngineKind::Sqlite => &[
            MaintenanceOp::Vacuum,
            MaintenanceOp::Analyze,
            MaintenanceOp::IntegrityCheck,
        ],
        EngineKind::DuckDb => &[
            MaintenanceOp::Checkpoint,
            MaintenanceOp::Vacuum,
            MaintenanceOp::Analyze,
        ],
        _ => &[],
    }
}

/// Concrete target for a maintenance operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceScope {
    Database,
    Table(String),
}

/// Builds the exact SQL statement for a maintenance operation, or explains what is missing.
pub fn build_maintenance_sql(
    engine: EngineKind,
    op: MaintenanceOp,
    scope: &MaintenanceScope,
    database: &str,
) -> Result<String, String> {
    if !available_ops(engine).contains(&op) {
        return Err(format!("{} is not supported on this engine.", op.label()));
    }
    let table_ref = match scope {
        MaintenanceScope::Table(t) => {
            let trimmed = t.trim();
            if trimmed.is_empty() {
                None
            } else {
                let (schema, name) = split_object_ref(engine, trimmed);
                Some(quote_qualified(engine, schema, name))
            }
        }
        MaintenanceScope::Database => None,
    };

    match (engine, op) {
        (EngineKind::Postgres, MaintenanceOp::Vacuum) => Ok(match table_ref {
            Some(t) => format!("VACUUM {t};"),
            None => "VACUUM;".into(),
        }),
        (EngineKind::Postgres, MaintenanceOp::VacuumAnalyze) => Ok(match table_ref {
            Some(t) => format!("VACUUM ANALYZE {t};"),
            None => "VACUUM ANALYZE;".into(),
        }),
        (EngineKind::Postgres, MaintenanceOp::Analyze) => Ok(match table_ref {
            Some(t) => format!("ANALYZE {t};"),
            None => "ANALYZE;".into(),
        }),
        (EngineKind::Postgres, MaintenanceOp::Reindex) => match table_ref {
            Some(t) => Ok(format!("REINDEX TABLE {t};")),
            None => {
                let db = database.trim();
                if db.is_empty() {
                    Err("Database name is required for REINDEX DATABASE.".into())
                } else {
                    Ok(format!("REINDEX DATABASE {};", quote_ident(engine, db)))
                }
            }
        },
        (EngineKind::MySql | EngineKind::MariaDb, MaintenanceOp::Analyze) => table_ref
            .map(|t| format!("ANALYZE TABLE {t};"))
            .ok_or_else(|| "Select a table to run ANALYZE TABLE.".into()),
        (EngineKind::MySql | EngineKind::MariaDb, MaintenanceOp::OptimizeTable) => table_ref
            .map(|t| format!("OPTIMIZE TABLE {t};"))
            .ok_or_else(|| "Select a table to run OPTIMIZE TABLE.".into()),
        (EngineKind::MySql | EngineKind::MariaDb, MaintenanceOp::CheckTable) => table_ref
            .map(|t| format!("CHECK TABLE {t};"))
            .ok_or_else(|| "Select a table to run CHECK TABLE.".into()),
        (EngineKind::Sqlite, MaintenanceOp::Vacuum) => Ok("VACUUM;".into()),
        (EngineKind::Sqlite, MaintenanceOp::Analyze) => Ok("ANALYZE;".into()),
        (EngineKind::Sqlite, MaintenanceOp::IntegrityCheck) => {
            Ok("PRAGMA integrity_check;".into())
        }
        (EngineKind::DuckDb, MaintenanceOp::Checkpoint) => Ok("CHECKPOINT;".into()),
        (EngineKind::DuckDb, MaintenanceOp::Vacuum) => Ok(match table_ref {
            Some(t) => format!("VACUUM {t};"),
            None => "VACUUM;".into(),
        }),
        (EngineKind::DuckDb, MaintenanceOp::Analyze) => Ok(match table_ref {
            Some(t) => format!("ANALYZE {t};"),
            None => "ANALYZE;".into(),
        }),
        _ => Err(format!("{} is not supported on this engine.", op.label())),
    }
}

/// Checks whether a maintenance operation is permitted under `access`.
pub fn check_maintenance_access(access: AccessMode, op: MaintenanceOp) -> Result<(), &'static str> {
    if access == AccessMode::ReadOnly && !op.is_read_only() {
        return Err("Connection is read-only; mutating maintenance operations are disabled.");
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

#[cfg(test)]
mod tests {
    use super::*;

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
            build_session_action_sql(EngineKind::Postgres, SessionAction::CancelQuery, 42),
            Some("SELECT pg_cancel_backend(42);".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::Postgres, SessionAction::TerminateSession, 42),
            Some("SELECT pg_terminate_backend(42);".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::MySql, SessionAction::CancelQuery, 99),
            Some("KILL QUERY 99;".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::MariaDb, SessionAction::TerminateSession, 99),
            Some("KILL 99;".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::Postgres, SessionAction::CancelQuery, 0),
            None
        );
        assert_eq!(
            build_session_action_sql(EngineKind::Sqlite, SessionAction::CancelQuery, 1),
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
}
