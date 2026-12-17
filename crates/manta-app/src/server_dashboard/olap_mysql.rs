//! Shared MySQL-wire OLAP Server Dashboard & Maintenance dialect for Apache Doris and
//! StarRocks (`SHOW FULL PROCESSLIST`, `KILL QUERY` / `KILL`, `ANALYZE TABLE`, and
//! `information_schema.user_privileges`).

use manta_core::connection::EngineKind;
use manta_core::driver::QueryResult;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind, Privilege,
    ServerMetrics, ServerRole, ServerSession, SessionAction, build_grant_sql_with,
    parse_roles_with_default_login, quote_sql_string, resolve_table_ref, val_bool, val_f64,
    val_non_empty_str, val_str,
};
use crate::grid::split_object_ref;

pub struct OlapMySqlDashboard {
    engine: EngineKind,
}

pub(crate) static DORIS_DASHBOARD: OlapMySqlDashboard = OlapMySqlDashboard {
    engine: EngineKind::Doris,
};
pub(crate) static STARROCKS_DASHBOARD: OlapMySqlDashboard = OlapMySqlDashboard {
    engine: EngineKind::StarRocks,
};

const OLAP_OPS: &[MaintenanceOp] = &[MaintenanceOp::Analyze];

const OLAP_DB_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
    Privilege::Create,
];

const OLAP_TABLE_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
    Privilege::Update,
    Privilege::Delete,
];

fn col_idx(result: &QueryResult, candidates: &[&str]) -> Option<usize> {
    candidates.iter().find_map(|name| {
        result
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    })
}

fn parse_grantee(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some((user_part, host_part)) = trimmed.rsplit_once('@') {
        let unquote = |s: &str| {
            let s = s.trim();
            if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
                s[1..s.len() - 1].replace("''", "'")
            } else {
                s.to_string()
            }
        };
        let name = unquote(user_part);
        let host = unquote(host_part);
        if !name.is_empty() {
            return (name, (!host.is_empty()).then_some(host));
        }
    }
    (trimmed.to_string(), None)
}

impl DashboardDialect for OlapMySqlDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        true
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some("SHOW FULL PROCESSLIST")
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some("SELECT @@version AS server_version, @@version_comment AS version_comment")
    }

    fn optional_status_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                COUNT(*) AS table_count, \
                COUNT(DISTINCT TABLE_SCHEMA) AS db_count \
             FROM information_schema.tables \
             WHERE TABLE_SCHEMA NOT IN ('information_schema', '__internal_schema', '_statistics_', 'mysql', 'performance_schema', 'sys')",
        )
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        let named = !result.columns.is_empty();
        let i_id = if named {
            col_idx(result, &["Id", "id"])
        } else {
            Some(0)
        };
        let i_user = if named {
            col_idx(result, &["User", "user", "username"])
        } else {
            Some(1)
        };
        let i_db = if named {
            col_idx(result, &["Db", "db", "database_name"])
        } else {
            Some(2)
        };
        let i_state = if named {
            col_idx(result, &["State", "state"])
        } else {
            Some(3)
        };
        let i_cmd = if named {
            col_idx(result, &["Command", "command"])
        } else {
            Some(4)
        };
        let i_dur = if named {
            col_idx(result, &["Time", "time", "duration_secs"])
        } else {
            Some(5)
        };
        let i_addr = if named {
            col_idx(result, &["Host", "host", "client_addr"])
        } else {
            Some(6)
        };
        let i_query = if named {
            col_idx(result, &["Info", "info", "query"])
        } else {
            Some(7)
        };
        let i_self = if named {
            col_idx(result, &["CurrentConnected", "is_self"])
        } else {
            Some(8)
        };

        result
            .rows
            .iter()
            .filter_map(|row| {
                let id = i_id.and_then(|i| val_non_empty_str(row, i))?;
                let command = i_cmd.map(|i| val_str(row, i)).unwrap_or_default();
                let state = i_state.map(|i| val_str(row, i)).unwrap_or_default();
                let is_active = if !command.is_empty() {
                    !command.eq_ignore_ascii_case("sleep")
                        && !command.eq_ignore_ascii_case("daemon")
                } else {
                    !state.eq_ignore_ascii_case("sleep") && !state.eq_ignore_ascii_case("idle")
                };
                let is_self = i_self.is_some_and(|i| {
                    val_bool(row, i)
                        || val_str(row, i).trim().eq_ignore_ascii_case("yes")
                });
                Some(ServerSession {
                    id,
                    user: i_user.map(|i| val_str(row, i)).unwrap_or_default(),
                    database: i_db.map(|i| val_str(row, i)).unwrap_or_default(),
                    state,
                    command,
                    duration_secs: i_dur.and_then(|i| val_f64(row, i)).map(|d| d.max(0.0)),
                    wait_event: None,
                    client_addr: i_addr.and_then(|i| val_non_empty_str(row, i)),
                    query: i_query.map(|i| val_str(row, i)).unwrap_or_default(),
                    is_self,
                    is_active,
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
        if let Some(prim) = primary
            && let Some(row) = prim.rows.first()
        {
            let named = !prim.columns.is_empty();
            let i_ver = if named {
                col_idx(prim, &["server_version", "version"])
            } else {
                Some(0)
            };
            let i_comment = if named {
                col_idx(prim, &["version_comment"])
            } else {
                Some(1)
            };
            let ver = i_ver.and_then(|i| val_non_empty_str(row, i));
            let comment = i_comment.and_then(|i| val_non_empty_str(row, i));
            metrics.server_version = match (ver, comment) {
                (Some(v), Some(c)) if !v.eq_ignore_ascii_case(&c) => Some(format!("{v} ({c})")),
                (Some(v), _) => Some(v),
                (None, Some(c)) => Some(c),
                (None, None) => None,
            };
        }

        if let Some(st) = status
            && let Some(row) = st.rows.first()
        {
            let named = !st.columns.is_empty();
            let i_tables = if named {
                col_idx(st, &["table_count"])
            } else {
                Some(0)
            };
            let i_dbs = if named {
                col_idx(st, &["db_count"])
            } else {
                Some(1)
            };
            if let Some(dbs) = i_dbs.and_then(|i| val_non_empty_str(row, i)) {
                metrics.extra.push(("Databases".into(), dbs));
            }
            if let Some(tables) = i_tables.and_then(|i| val_non_empty_str(row, i)) {
                metrics.extra.push(("Tables".into(), tables));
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
        OLAP_OPS
    }

    fn maintenance_scope_kind(&self, op: MaintenanceOp) -> OpScopeKind {
        match op {
            MaintenanceOp::Analyze => OpScopeKind::TableOnly,
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Reindex
            | MaintenanceOp::OptimizeTable
            | MaintenanceOp::CheckTable
            | MaintenanceOp::IntegrityCheck
            | MaintenanceOp::Checkpoint => OpScopeKind::DatabaseOnly,
        }
    }

    fn build_maintenance_sql(
        &self,
        op: MaintenanceOp,
        scope: &MaintenanceScope,
        _database: &str,
    ) -> Result<String, String> {
        let table_ref = resolve_table_ref(self.engine, scope);
        match op {
            MaintenanceOp::Analyze => table_ref
                .map(|t| format!("ANALYZE TABLE {t};"))
                .ok_or_else(|| "Select a table to run ANALYZE TABLE.".into()),
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Reindex
            | MaintenanceOp::OptimizeTable
            | MaintenanceOp::CheckTable
            | MaintenanceOp::IntegrityCheck
            | MaintenanceOp::Checkpoint => {
                Err(format!("{} is not supported on this engine.", op.label()))
            }
        }
    }

    fn roles_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                GRANTEE AS grantee, \
                MAX(CASE WHEN PRIVILEGE_TYPE IN ('ADMIN_PRIV', 'GRANT_PRIV', 'SUPER') THEN 1 ELSE 0 END) AS is_superuser \
             FROM information_schema.user_privileges \
             GROUP BY GRANTEE \
             ORDER BY GRANTEE ASC \
             LIMIT 500",
        )
    }

    fn parse_roles(&self, result: &QueryResult) -> Vec<ServerRole> {
        if col_idx(result, &["name"]).is_some() {
            return parse_roles_with_default_login(result, true);
        }
        let i_grantee = col_idx(result, &["grantee"]).unwrap_or(0);
        let i_super = col_idx(result, &["is_superuser"]);
        result
            .rows
            .iter()
            .filter_map(|row| {
                let raw = val_non_empty_str(row, i_grantee)?;
                let (name, host) = parse_grantee(&raw);
                if name.is_empty() {
                    return None;
                }
                Some(ServerRole {
                    name,
                    host,
                    can_login: true,
                    is_superuser: i_super.is_some_and(|i| val_bool(row, i)),
                    can_create_db: false,
                    can_create_role: false,
                    connection_limit: None,
                })
            })
            .collect()
    }

    fn role_grants_query(&self, role: &ServerRole) -> Option<String> {
        let host = role.host.as_deref().unwrap_or("%");
        let grantee = format!(
            "{}@{}",
            quote_sql_string(&role.name),
            quote_sql_string(host)
        );
        let g = quote_sql_string(&grantee);
        Some(format!(
            "SELECT CONCAT(PRIVILEGE_TYPE, ' ON *.*') AS grant_line \
             FROM information_schema.user_privileges \
             WHERE GRANTEE = {g} \
             UNION ALL \
             SELECT CONCAT(PRIVILEGE_TYPE, ' ON ', TABLE_SCHEMA, '.*') AS grant_line \
             FROM information_schema.schema_privileges \
             WHERE GRANTEE = {g} \
             UNION ALL \
             SELECT CONCAT(PRIVILEGE_TYPE, ' ON ', TABLE_SCHEMA, '.', TABLE_NAME) AS grant_line \
             FROM information_schema.table_privileges \
             WHERE GRANTEE = {g} \
             ORDER BY grant_line ASC \
             LIMIT 300"
        ))
    }

    fn available_privileges(&self, scope: GrantScopeKind) -> &'static [Privilege] {
        match scope {
            GrantScopeKind::Database => OLAP_DB_PRIVILEGES,
            GrantScopeKind::Table => OLAP_TABLE_PRIVILEGES,
            GrantScopeKind::Columns => &[],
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
            self.engine,
            valid,
            action,
            scope,
            columns_csv,
            privileges,
            || match scope {
                GrantScopeKind::Database => {
                    if database.trim().is_empty() {
                        return Err("No active database selected.".into());
                    }
                    Ok(format!(
                        "{}.*",
                        quote_ident(self.engine, database.trim())
                    ))
                }
                GrantScopeKind::Table | GrantScopeKind::Columns => {
                    let tbl = table
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .ok_or_else(|| "Select a target table.".to_string())?;
                    let (schema, name) = split_object_ref(self.engine, tbl);
                    let db =
                        schema.or_else(|| (!database.trim().is_empty()).then_some(database.trim()));
                    Ok(quote_qualified(self.engine, db, name))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_dashboard::{
        GrantAction, GrantScopeKind, Privilege, ServerRole, SessionAction, build_maintenance_sql,
        build_session_action_sql, parse_roles,
    };
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, QueryResult, Value};

    #[test]
    fn olap_mysql_dashboard_queries_pass_classifier_for_doris_and_starrocks() {
        for (engine, dash) in [
            (EngineKind::Doris, &DORIS_DASHBOARD),
            (EngineKind::StarRocks, &STARROCKS_DASHBOARD),
        ] {
            let role = ServerRole {
                name: "root".into(),
                host: Some("%".into()),
                can_login: true,
                is_superuser: true,
                can_create_db: false,
                can_create_role: false,
                connection_limit: None,
            };
            for sql in [
                dash.sessions_query().unwrap(),
                dash.metrics_query().unwrap(),
                dash.optional_status_query().unwrap(),
                dash.roles_query().unwrap(),
                &dash.role_grants_query(&role).unwrap(),
            ] {
                assert_eq!(
                    QueryClassifier::classify(engine, sql).kind,
                    StatementKind::Read,
                    "{engine:?} dashboard query must classify as Read: {sql}"
                );
            }
        }
    }

    #[test]
    fn olap_mysql_dashboard_parses_processlist_metrics_and_roles() {
        // Real Doris/StarRocks SHOW FULL PROCESSLIST shape (`CurrentConnected`, `Id`, `User`, ...)
        let proc_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "CurrentConnected".into(), ..Default::default() },
                ColumnInfo { name: "Id".into(), ..Default::default() },
                ColumnInfo { name: "User".into(), ..Default::default() },
                ColumnInfo { name: "Host".into(), ..Default::default() },
                ColumnInfo { name: "Db".into(), ..Default::default() },
                ColumnInfo { name: "Command".into(), ..Default::default() },
                ColumnInfo { name: "Time".into(), ..Default::default() },
                ColumnInfo { name: "State".into(), ..Default::default() },
                ColumnInfo { name: "Info".into(), ..Default::default() },
            ],
            rows: vec![
                vec![
                    Value::Text(String::new()),
                    Value::Int(42),
                    Value::Text("analyst".into()),
                    Value::Text("10.0.0.5:41234".into()),
                    Value::Text("analytics".into()),
                    Value::Text("Query".into()),
                    Value::Int(12),
                    Value::Text("RUNNING".into()),
                    Value::Text("SELECT SUM(amount) FROM orders".into()),
                ],
                vec![
                    Value::Text("Yes".into()),
                    Value::Int(43),
                    Value::Text("root".into()),
                    Value::Text("127.0.0.1:50001".into()),
                    Value::Text("analytics".into()),
                    Value::Text("Sleep".into()),
                    Value::Int(1),
                    Value::Text(String::new()),
                    Value::Text(String::new()),
                ],
            ],
            ..Default::default()
        };

        let sessions = DORIS_DASHBOARD.parse_sessions(&proc_res);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "42");
        assert_eq!(sessions[0].user, "analyst");
        assert_eq!(sessions[0].database, "analytics");
        assert_eq!(sessions[0].duration_secs, Some(12.0));
        assert_eq!(sessions[0].client_addr.as_deref(), Some("10.0.0.5:41234"));
        assert!(sessions[0].is_active && !sessions[0].is_self);
        assert!(!sessions[1].is_active && sessions[1].is_self);

        let metrics_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "server_version".into(), ..Default::default() },
                ColumnInfo { name: "version_comment".into(), ..Default::default() },
            ],
            rows: vec![vec![
                Value::Text("5.7.99".into()),
                Value::Text("Apache Doris version doris-2.1.5".into()),
            ]],
            ..Default::default()
        };
        let status_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "table_count".into(), ..Default::default() },
                ColumnInfo { name: "db_count".into(), ..Default::default() },
            ],
            rows: vec![vec![Value::Int(14), Value::Int(3)]],
            ..Default::default()
        };
        let m = STARROCKS_DASHBOARD.parse_metrics(&sessions, Some(&metrics_res), Some(&status_res));
        assert_eq!(m.active_connections, 1);
        assert_eq!(m.total_connections, 2);
        assert_eq!(
            m.server_version.as_deref(),
            Some("5.7.99 (Apache Doris version doris-2.1.5)")
        );
        assert_eq!(
            m.extra,
            vec![("Databases".into(), "3".into()), ("Tables".into(), "14".into())]
        );

        let roles_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "grantee".into(), ..Default::default() },
                ColumnInfo { name: "is_superuser".into(), ..Default::default() },
            ],
            rows: vec![
                vec![Value::Text("'root'@'%'".into()), Value::Int(1)],
                vec![Value::Text("'bi'@'10.0.%'".into()), Value::Int(0)],
            ],
            ..Default::default()
        };
        let roles = parse_roles(EngineKind::Doris, &roles_res);
        assert_eq!(roles.len(), 2);
        assert_eq!(roles[0].name, "root");
        assert_eq!(roles[0].host.as_deref(), Some("%"));
        assert!(roles[0].is_superuser);
        assert_eq!(roles[1].name, "bi");
        assert_eq!(roles[1].host.as_deref(), Some("10.0.%"));
        assert!(!roles[1].is_superuser);
    }

    #[test]
    fn olap_mysql_session_actions_maintenance_and_grants() {
        for engine in [EngineKind::Doris, EngineKind::StarRocks] {
            assert_eq!(
                build_session_action_sql(engine, SessionAction::CancelQuery, "42"),
                Some("KILL QUERY 42;".into())
            );
            assert_eq!(
                build_session_action_sql(engine, SessionAction::TerminateSession, "42"),
                Some("KILL 42;".into())
            );
            assert_eq!(
                build_session_action_sql(engine, SessionAction::CancelQuery, "0"),
                None
            );

            assert_eq!(
                build_maintenance_sql(
                    engine,
                    MaintenanceOp::Analyze,
                    &MaintenanceScope::Table("orders".into()),
                    "analytics",
                )
                .unwrap(),
                "ANALYZE TABLE `orders`;"
            );
            assert!(
                build_maintenance_sql(
                    engine,
                    MaintenanceOp::Vacuum,
                    &MaintenanceScope::Database,
                    "analytics",
                )
                .is_err()
            );
        }

        let role = ServerRole {
            name: "analyst".into(),
            host: Some("%".into()),
            can_login: true,
            is_superuser: false,
            can_create_db: false,
            can_create_role: false,
            connection_limit: None,
        };
        assert_eq!(
            DORIS_DASHBOARD
                .build_grant_sql(
                    GrantAction::Grant,
                    &role,
                    GrantScopeKind::Database,
                    "analytics",
                    None,
                    "",
                    &[Privilege::Select],
                )
                .unwrap(),
            "GRANT SELECT ON `analytics`.* TO 'analyst'@'%';"
        );
        assert!(
            STARROCKS_DASHBOARD
                .build_grant_sql(
                    GrantAction::Grant,
                    &role,
                    GrantScopeKind::Columns,
                    "analytics",
                    Some("orders"),
                    "id",
                    &[Privilege::Select],
                )
                .is_err()
        );
    }
}
