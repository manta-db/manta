use crate::i18n::tr;
use crate::trf;
use manta_core::connection::EngineKind;
use manta_core::driver::QueryResult;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    COLUMN_PRIVILEGES, GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind,
    Privilege, ServerMetrics, ServerRole, ServerSession, SessionAction, TABLE_PRIVILEGES,
    build_grant_sql_with, parse_roles_with_default_login, quote_sql_string, resolve_table_ref,
    val_bool, val_f64, val_non_empty_str, val_str, val_u64,
};
use crate::grid::split_object_ref;

pub struct MySqlDashboard {
    is_mariadb: bool,
}

pub(crate) static MYSQL_DASHBOARD: MySqlDashboard = MySqlDashboard { is_mariadb: false };
pub(crate) static MARIADB_DASHBOARD: MySqlDashboard = MySqlDashboard { is_mariadb: true };

const MYSQL_OPS: &[MaintenanceOp] = &[
    MaintenanceOp::Analyze,
    MaintenanceOp::OptimizeTable,
    MaintenanceOp::CheckTable,
];

const MYSQL_DB_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
    Privilege::Update,
    Privilege::Delete,
    Privilege::Create,
];

impl DashboardDialect for MySqlDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        true
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some(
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
        )
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some(
            "SELECT CAST(@@global.max_connections AS SIGNED) AS max_connections, \
                    @@version AS server_version",
        )
    }

    fn optional_status_query(&self) -> Option<&'static str> {
        if self.is_mariadb {
            Some(
                "SELECT VARIABLE_NAME, VARIABLE_VALUE \
                 FROM information_schema.GLOBAL_STATUS \
                 WHERE VARIABLE_NAME IN ('Uptime', 'Slow_queries', 'Questions')",
            )
        } else {
            Some(
                "SELECT VARIABLE_NAME, VARIABLE_VALUE \
                 FROM performance_schema.global_status \
                 WHERE VARIABLE_NAME IN ('Uptime', 'Slow_queries', 'Questions')",
            )
        }
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        result
            .rows
            .iter()
            .filter_map(|row| {
                let id = val_non_empty_str(row, 0)?;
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
                    node: None,
                })
            })
            .collect()
    }

    fn parse_metrics(
        &self,
        sessions: &[ServerSession],
        primary: Option<&QueryResult>,
        status: Option<&QueryResult>,
    ) -> ServerMetrics {
        let mut metrics = base_metrics(sessions);
        let Some(row) = primary.and_then(|r| r.rows.first()) else {
            return metrics;
        };
        metrics.max_connections = val_u64(row, 0);
        metrics.server_version = val_non_empty_str(row, 1);
        if let Some(st) = status {
            for srow in &st.rows {
                let name = val_str(srow, 0);
                let val = val_str(srow, 1);
                match name.to_ascii_lowercase().as_str() {
                    "uptime" => metrics.uptime_secs = val.trim().parse::<u64>().ok(),
                    "slow_queries" => metrics.extra.push((tr("Slow queries").into(), val)),
                    "questions" => metrics.extra.push((tr("Queries").into(), val)),
                    _ => {}
                }
            }
        }
        metrics
    }

    fn build_session_action_sql(&self, action: SessionAction, id: &str) -> Option<String> {
        let conn_id = id.trim().parse::<i64>().ok().filter(|&n| n > 0)?;
        match action {
            SessionAction::CancelQuery => Some(format!("KILL QUERY {conn_id};")),
            SessionAction::TerminateSession => Some(format!("KILL {conn_id};")),
        }
    }

    fn available_ops(&self) -> &'static [MaintenanceOp] {
        MYSQL_OPS
    }

    fn maintenance_scope_kind(&self, op: MaintenanceOp) -> OpScopeKind {
        match op {
            MaintenanceOp::Analyze
            | MaintenanceOp::OptimizeTable
            | MaintenanceOp::CheckTable => OpScopeKind::TableOnly,
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Reindex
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
        _database: &str,
    ) -> Result<String, String> {
        let table_ref = resolve_table_ref(EngineKind::MySql, scope);
        match op {
            MaintenanceOp::Analyze => table_ref
                .map(|t| format!("ANALYZE TABLE {t};"))
                .ok_or_else(|| tr("Select a table to run ANALYZE TABLE.").into()),
            MaintenanceOp::OptimizeTable => table_ref
                .map(|t| format!("OPTIMIZE TABLE {t};"))
                .ok_or_else(|| tr("Select a table to run OPTIMIZE TABLE.").into()),
            MaintenanceOp::CheckTable => table_ref
                .map(|t| format!("CHECK TABLE {t};"))
                .ok_or_else(|| tr("Select a table to run CHECK TABLE.").into()),
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Reindex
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
                User AS name, \
                Host AS host, \
                (Super_priv = 'Y') AS is_superuser, \
                (Create_priv = 'Y') AS can_create_db, \
                (Create_user_priv = 'Y') AS can_create_role \
             FROM mysql.user \
             ORDER BY User ASC, Host ASC \
             LIMIT 500",
        )
    }

    fn parse_roles(&self, result: &QueryResult) -> Vec<ServerRole> {
        parse_roles_with_default_login(result, true)
    }

    fn role_grants_query(&self, role: &ServerRole) -> Option<String> {
        let host = role.host.as_deref().unwrap_or("%");
        Some(format!(
            "SHOW GRANTS FOR {}@{}",
            quote_sql_string(&role.name),
            quote_sql_string(host)
        ))
    }

    fn available_privileges(&self, scope: GrantScopeKind) -> &'static [Privilege] {
        match scope {
            GrantScopeKind::Database => MYSQL_DB_PRIVILEGES,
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
            EngineKind::MySql,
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
                        "{}.*",
                        quote_ident(EngineKind::MySql, database.trim())
                    ))
                }
                GrantScopeKind::Table | GrantScopeKind::Columns => {
                    let tbl = table
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .ok_or_else(|| tr("Select a target table.").to_string())?;
                    let (schema, name) = split_object_ref(EngineKind::MySql, tbl);
                    let db =
                        schema.or_else(|| (!database.trim().is_empty()).then_some(database.trim()));
                    Ok(quote_qualified(EngineKind::MySql, db, name))
                }
            },
            || {
                let host = role.host.as_deref().unwrap_or("%");
                format!(
                    "{}@{}",
                    quote_sql_string(&role.name),
                    quote_sql_string(host)
                )
            },
        )
    }
}
