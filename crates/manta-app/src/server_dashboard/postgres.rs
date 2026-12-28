use crate::i18n::tr;
use crate::trf;
use manta_core::connection::EngineKind;
use manta_core::driver::QueryResult;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    COLUMN_PRIVILEGES, GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind,
    Privilege, ServerMetrics, ServerRole, ServerSession, SessionAction, TABLE_PRIVILEGES,
    build_grant_sql_with, format_bytes, parse_roles_with_default_login, quote_sql_string,
    resolve_table_ref, val_bool, val_f64, val_non_empty_str, val_str, val_u64,
};
use crate::grid::split_object_ref;

pub struct PostgresDashboard;

pub(crate) static POSTGRES_DASHBOARD: PostgresDashboard = PostgresDashboard;

const POSTGRES_OPS: &[MaintenanceOp] = &[
    MaintenanceOp::VacuumAnalyze,
    MaintenanceOp::Vacuum,
    MaintenanceOp::Analyze,
    MaintenanceOp::Reindex,
];

const POSTGRES_DB_PRIVILEGES: &[Privilege] = &[Privilege::All, Privilege::Connect, Privilege::Create];

impl DashboardDialect for PostgresDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        true
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some(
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
        )
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                current_setting('max_connections')::bigint AS max_connections, \
                EXTRACT(EPOCH FROM (clock_timestamp() - pg_postmaster_start_time()))::bigint AS uptime_secs, \
                pg_database_size(current_database())::bigint AS db_size_bytes, \
                COALESCE(ROUND(100.0 * blks_hit / NULLIF(blks_hit + blks_read, 0), 1)::double precision, 100.0) AS cache_hit_pct, \
                COALESCE(current_setting('server_version'), '') AS server_version \
             FROM pg_stat_database \
             WHERE datname = current_database()",
        )
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        result
            .rows
            .iter()
            .filter_map(|row| {
                let id = val_non_empty_str(row, 0)?;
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
                    node: None,
                })
            })
            .collect()
    }

    fn parse_metrics(
        &self,
        sessions: &[ServerSession],
        primary: Option<&QueryResult>,
        _status: Option<&QueryResult>,
    ) -> ServerMetrics {
        let mut metrics = base_metrics(sessions);
        let Some(row) = primary.and_then(|r| r.rows.first()) else {
            return metrics;
        };
        metrics.max_connections = val_u64(row, 0);
        metrics.uptime_secs = val_u64(row, 1);
        if let Some(bytes) = val_u64(row, 2) {
            metrics.extra.push((tr("DB size").into(), format_bytes(bytes)));
        }
        if let Some(pct) = val_f64(row, 3) {
            metrics
                .extra
                .push((tr("Cache hit").into(), format!("{pct:.1}%")));
        }
        metrics.server_version = val_non_empty_str(row, 4);
        metrics
    }

    fn build_session_action_sql(&self, action: SessionAction, id: &str) -> Option<String> {
        let pid = id.trim().parse::<i64>().ok().filter(|&n| n > 0)?;
        match action {
            SessionAction::CancelQuery => Some(format!("SELECT pg_cancel_backend({pid});")),
            SessionAction::TerminateSession => Some(format!("SELECT pg_terminate_backend({pid});")),
        }
    }

    fn available_ops(&self) -> &'static [MaintenanceOp] {
        POSTGRES_OPS
    }

    fn maintenance_scope_kind(&self, op: MaintenanceOp) -> OpScopeKind {
        match op {
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Analyze
            | MaintenanceOp::Reindex => OpScopeKind::DatabaseOrTable,
            MaintenanceOp::OptimizeTable
            | MaintenanceOp::CheckTable
            | MaintenanceOp::IntegrityCheck
            | MaintenanceOp::Checkpoint
            | MaintenanceOp::MongoValidate
            | MaintenanceOp::MongoCollStats
            | MaintenanceOp::MongoCompact
            | MaintenanceOp::RedisSlowLog
            | MaintenanceOp::RedisMemoryDoctor
            | MaintenanceOp::RedisSlowLogReset
            | MaintenanceOp::RedisBgSave
            | MaintenanceOp::RedisRewriteAof => OpScopeKind::DatabaseOnly,
        }
    }

    fn build_maintenance_sql(
        &self,
        op: MaintenanceOp,
        scope: &MaintenanceScope,
        database: &str,
    ) -> Result<String, String> {
        let table_ref = resolve_table_ref(EngineKind::Postgres, scope);
        match op {
            MaintenanceOp::Vacuum => Ok(match table_ref {
                Some(t) => format!("VACUUM {t};"),
                None => "VACUUM;".into(),
            }),
            MaintenanceOp::VacuumAnalyze => Ok(match table_ref {
                Some(t) => format!("VACUUM ANALYZE {t};"),
                None => "VACUUM ANALYZE;".into(),
            }),
            MaintenanceOp::Analyze => Ok(match table_ref {
                Some(t) => format!("ANALYZE {t};"),
                None => "ANALYZE;".into(),
            }),
            MaintenanceOp::Reindex => match table_ref {
                Some(t) => Ok(format!("REINDEX TABLE {t};")),
                None => {
                    let db = database.trim();
                    if db.is_empty() {
                        Err(tr("Database name is required for REINDEX DATABASE.").into())
                    } else {
                        Ok(format!(
                            "REINDEX DATABASE {};",
                            quote_ident(EngineKind::Postgres, db)
                        ))
                    }
                }
            },
            MaintenanceOp::OptimizeTable
            | MaintenanceOp::CheckTable
            | MaintenanceOp::IntegrityCheck
            | MaintenanceOp::Checkpoint
            | MaintenanceOp::MongoValidate
            | MaintenanceOp::MongoCollStats
            | MaintenanceOp::MongoCompact
            | MaintenanceOp::RedisSlowLog
            | MaintenanceOp::RedisMemoryDoctor
            | MaintenanceOp::RedisSlowLogReset
            | MaintenanceOp::RedisBgSave
            | MaintenanceOp::RedisRewriteAof => {
                Err(trf!("{operation} is not supported on this engine.", operation = op.label()))
            }
        }
    }

    fn roles_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                rolname AS name, \
                rolcanlogin AS can_login, \
                rolsuper AS is_superuser, \
                rolcreatedb AS can_create_db, \
                rolcreaterole AS can_create_role, \
                rolconnlimit::bigint AS conn_limit \
             FROM pg_roles \
             ORDER BY rolsuper DESC, rolcanlogin DESC, rolname ASC \
             LIMIT 500",
        )
    }

    fn parse_roles(&self, result: &QueryResult) -> Vec<ServerRole> {
        parse_roles_with_default_login(result, false)
    }

    fn role_grants_query(&self, role: &ServerRole) -> Option<String> {
        let r = quote_sql_string(&role.name);
        Some(format!(
            "SELECT \
                privilege_type || ' ON TABLE ' || table_schema || '.' || table_name AS grant_line \
             FROM information_schema.role_table_grants \
             WHERE grantee = {r} \
             UNION ALL \
             SELECT \
                privilege_type || ' (' || column_name || ') ON TABLE ' || table_schema || '.' || table_name AS grant_line \
             FROM information_schema.role_column_grants \
             WHERE grantee = {r} \
             ORDER BY grant_line ASC \
             LIMIT 300"
        ))
    }

    fn available_privileges(&self, scope: GrantScopeKind) -> &'static [Privilege] {
        match scope {
            GrantScopeKind::Database => POSTGRES_DB_PRIVILEGES,
            GrantScopeKind::Table => TABLE_PRIVILEGES,
            GrantScopeKind::Columns => COLUMN_PRIVILEGES,
        }
    }

    fn build_grant_sql(
        &self,
        action: GrantAction,
        role: &ServerRole,
        scope: GrantScopeKind,
        database: &str,
        table: Option<&str>,
        columns_csv: &str,
        privileges: &[Privilege],
    ) -> Result<String, String> {
        let valid = self.available_privileges(scope);
        build_grant_sql_with(
            EngineKind::Postgres,
            valid,
            action,
            scope,
            columns_csv,
            privileges,
            || match scope {
                GrantScopeKind::Database => {
                    if database.trim().is_empty() {
                        return Err(tr("No active database selected.").into());
                    }
                    Ok(format!(
                        "DATABASE {}",
                        quote_ident(EngineKind::Postgres, database.trim())
                    ))
                }
                GrantScopeKind::Table | GrantScopeKind::Columns => {
                    let tbl = table
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .ok_or_else(|| tr("Select a target table.").to_string())?;
                    let (schema, name) = split_object_ref(EngineKind::Postgres, tbl);
                    Ok(format!(
                        "TABLE {}",
                        quote_qualified(EngineKind::Postgres, schema, name)
                    ))
                }
            },
            || quote_ident(EngineKind::Postgres, &role.name),
        )
    }
}
