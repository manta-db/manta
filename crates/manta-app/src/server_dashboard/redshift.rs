//! Amazon Redshift Server Dashboard & Maintenance dialect (`STV_RECENTS`, `SVV_TABLE_INFO`,
//! `PG_USER`, `CANCEL` / `pg_terminate_backend`, `VACUUM`, and `ANALYZE`).

use crate::i18n::tr;
use crate::trf;
use manta_core::connection::EngineKind;
use manta_core::driver::QueryResult;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind, Privilege,
    ServerMetrics, ServerRole, ServerSession, SessionAction, TABLE_PRIVILEGES,
    build_grant_sql_with, format_bytes, parse_roles_with_default_login, quote_sql_string,
    resolve_table_ref, val_bool, val_f64, val_non_empty_str, val_str, val_u64,
};
use crate::grid::split_object_ref;

pub struct RedshiftDashboard;

pub(crate) static REDSHIFT_DASHBOARD: RedshiftDashboard = RedshiftDashboard;

const REDSHIFT_OPS: &[MaintenanceOp] = &[MaintenanceOp::Vacuum, MaintenanceOp::Analyze];

const REDSHIFT_DB_PRIVILEGES: &[Privilege] = &[Privilege::All, Privilege::Create];
const REDSHIFT_COLUMN_PRIVILEGES: &[Privilege] = &[Privilege::Select, Privilege::Update];

fn col_idx(result: &QueryResult, candidates: &[&str]) -> Option<usize> {
    candidates.iter().find_map(|name| {
        result
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    })
}

impl DashboardDialect for RedshiftDashboard {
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
                TRIM(user_name) AS username, \
                TRIM(db_name) AS database_name, \
                TRIM(status) AS state, \
                'Query' AS command, \
                (duration::double precision / 1000000.0) AS duration_secs, \
                '' AS wait_event, \
                '' AS client_addr, \
                TRIM(query) AS query, \
                (pid = pg_backend_pid()) AS is_self \
             FROM stv_recents \
             WHERE pid > 0 \
             ORDER BY (TRIM(status) = 'Running') DESC, starttime DESC \
             LIMIT 200",
        )
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some("SELECT version() AS server_version")
    }

    fn optional_status_query(&self) -> Option<&'static str> {
        Some(
            "SELECT 'Tables' AS metric, COUNT(*)::bigint AS value FROM svv_table_info \
             UNION ALL \
             SELECT 'Storage MB' AS metric, COALESCE(SUM(size), 0)::bigint AS value FROM svv_table_info \
             UNION ALL \
             SELECT 'In-flight' AS metric, COUNT(*)::bigint AS value FROM stv_inflight",
        )
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        let named = !result.columns.is_empty();
        let i_id = if named {
            col_idx(result, &["id", "pid", "procpid"])
        } else {
            Some(0)
        };
        let i_user = if named {
            col_idx(result, &["username", "user_name", "usename"])
        } else {
            Some(1)
        };
        let i_db = if named {
            col_idx(result, &["database_name", "db_name", "datname"])
        } else {
            Some(2)
        };
        let i_state = if named {
            col_idx(result, &["state", "status"])
        } else {
            Some(3)
        };
        let i_cmd = if named {
            col_idx(result, &["command"])
        } else {
            Some(4)
        };
        let i_dur = if named {
            col_idx(result, &["duration_secs", "duration"])
        } else {
            Some(5)
        };
        let i_wait = if named {
            col_idx(result, &["wait_event"])
        } else {
            Some(6)
        };
        let i_addr = if named {
            col_idx(result, &["client_addr", "remotehost"])
        } else {
            Some(7)
        };
        let i_query = if named {
            col_idx(result, &["query", "current_query"])
        } else {
            Some(8)
        };
        let i_self = if named {
            col_idx(result, &["is_self"])
        } else {
            Some(9)
        };

        result
            .rows
            .iter()
            .filter_map(|row| {
                let id = i_id.and_then(|i| val_non_empty_str(row, i))?;
                let state = i_state
                    .and_then(|i| val_non_empty_str(row, i))
                    .unwrap_or_else(|| "Running".to_string());
                let is_active = state.eq_ignore_ascii_case("running")
                    || state.eq_ignore_ascii_case("active");
                Some(ServerSession {
                    id,
                    user: i_user.map(|i| val_str(row, i)).unwrap_or_default(),
                    database: i_db.map(|i| val_str(row, i)).unwrap_or_default(),
                    state,
                    command: i_cmd
                        .and_then(|i| val_non_empty_str(row, i))
                        .unwrap_or_else(|| "Query".to_string()),
                    duration_secs: i_dur.and_then(|i| val_f64(row, i)).map(|d| d.max(0.0)),
                    wait_event: i_wait.and_then(|i| val_non_empty_str(row, i)),
                    client_addr: i_addr.and_then(|i| val_non_empty_str(row, i)),
                    query: i_query.map(|i| val_str(row, i)).unwrap_or_default(),
                    is_self: i_self.is_some_and(|i| val_bool(row, i)),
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
        if let Some(prim) = primary
            && let Some(row) = prim.rows.first()
        {
            let named = !prim.columns.is_empty();
            let i_ver = if named {
                col_idx(prim, &["server_version", "version"])
            } else {
                Some(0)
            };
            metrics.server_version = i_ver.and_then(|i| val_non_empty_str(row, i));
        }

        if let Some(st) = status {
            for row in &st.rows {
                let metric_name = val_str(row, 0);
                let val_text = val_str(row, 1);
                match metric_name.as_str() {
                    "Tables" => metrics.extra.push((tr("Tables").into(), val_text)),
                    "Storage MB" => {
                        if let Some(mb) = val_u64(row, 1) {
                            metrics.extra.push((
                                tr("Storage").into(),
                                format_bytes(mb.saturating_mul(1024 * 1024)),
                            ));
                        }
                    }
                    "In-flight" => metrics.extra.push(("In-flight".into(), val_text)),
                    _ => {}
                }
            }
        }
        metrics
    }

    fn build_session_action_sql(&self, action: SessionAction, id: &str) -> Option<String> {
        let pid = id.trim().parse::<i64>().ok().filter(|&n| n > 0)?;
        match action {
            SessionAction::CancelQuery => Some(format!("CANCEL {pid};")),
            SessionAction::TerminateSession => Some(format!("SELECT pg_terminate_backend({pid});")),
        }
    }

    fn available_ops(&self) -> &'static [MaintenanceOp] {
        REDSHIFT_OPS
    }

    fn maintenance_scope_kind(&self, op: MaintenanceOp) -> OpScopeKind {
        match op {
            MaintenanceOp::Vacuum | MaintenanceOp::Analyze => OpScopeKind::DatabaseOrTable,
            MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Reindex
            | MaintenanceOp::OptimizeTable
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
        _database: &str,
    ) -> Result<String, String> {
        let table_ref = resolve_table_ref(EngineKind::Redshift, scope);
        match op {
            MaintenanceOp::Vacuum => Ok(match table_ref {
                Some(t) => format!("VACUUM {t};"),
                None => "VACUUM;".into(),
            }),
            MaintenanceOp::Analyze => Ok(match table_ref {
                Some(t) => format!("ANALYZE {t};"),
                None => "ANALYZE;".into(),
            }),
            MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Reindex
            | MaintenanceOp::OptimizeTable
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
                usename AS name, \
                TRUE AS can_login, \
                usesuper AS is_superuser, \
                usecreatedb AS can_create_db, \
                FALSE AS can_create_role, \
                NULL::bigint AS conn_limit \
             FROM pg_user \
             ORDER BY usesuper DESC, usename ASC \
             LIMIT 500",
        )
    }

    fn parse_roles(&self, result: &QueryResult) -> Vec<ServerRole> {
        parse_roles_with_default_login(result, true)
    }

    fn role_grants_query(&self, role: &ServerRole) -> Option<String> {
        let r = quote_sql_string(&role.name);
        Some(format!(
            "SELECT \
                privilege_type || ' ON TABLE ' || table_schema || '.' || table_name AS grant_line \
             FROM information_schema.table_privileges \
             WHERE grantee = {r} \
             ORDER BY grant_line ASC \
             LIMIT 300"
        ))
    }

    fn available_privileges(&self, scope: GrantScopeKind) -> &'static [Privilege] {
        match scope {
            GrantScopeKind::Database => REDSHIFT_DB_PRIVILEGES,
            GrantScopeKind::Table => TABLE_PRIVILEGES,
            GrantScopeKind::Columns => REDSHIFT_COLUMN_PRIVILEGES,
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
            EngineKind::Redshift,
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
                        quote_ident(EngineKind::Redshift, database.trim())
                    ))
                }
                GrantScopeKind::Table | GrantScopeKind::Columns => {
                    let tbl = table
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .ok_or_else(|| tr("Select a target table.").to_string())?;
                    let (schema, name) = split_object_ref(EngineKind::Redshift, tbl);
                    Ok(format!(
                        "TABLE {}",
                        quote_qualified(EngineKind::Redshift, schema, name)
                    ))
                }
            },
            || quote_ident(EngineKind::Redshift, &role.name),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_dashboard::{
        GrantAction, GrantScopeKind, Privilege, ServerRole, SessionAction, build_maintenance_sql,
        build_session_action_sql,
    };
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, QueryResult, Value};

    #[test]
    fn redshift_dashboard_queries_pass_classifier_and_parse_sessions_and_metrics() {
        let sess_sql = REDSHIFT_DASHBOARD.sessions_query().unwrap();
        assert!(sess_sql.contains("pid > 0"), "{sess_sql}");
        for sql in [
            sess_sql,
            REDSHIFT_DASHBOARD.metrics_query().unwrap(),
            REDSHIFT_DASHBOARD.optional_status_query().unwrap(),
            REDSHIFT_DASHBOARD.roles_query().unwrap(),
            &REDSHIFT_DASHBOARD
                .role_grants_query(&ServerRole {
                    name: "analyst".into(),
                    host: None,
                    can_login: true,
                    is_superuser: false,
                    can_create_db: false,
                    can_create_role: false,
                    connection_limit: None,
                    missing_on: 0,
                })
                .unwrap(),
        ] {
            assert_eq!(
                QueryClassifier::classify(EngineKind::Redshift, sql).kind,
                StatementKind::Read,
                "Redshift dashboard query must classify as Read: {sql}"
            );
        }

        let res = QueryResult {
            columns: vec![
                ColumnInfo { name: "id".into(), ..Default::default() },
                ColumnInfo { name: "username".into(), ..Default::default() },
                ColumnInfo { name: "database_name".into(), ..Default::default() },
                ColumnInfo { name: "state".into(), ..Default::default() },
                ColumnInfo { name: "command".into(), ..Default::default() },
                ColumnInfo { name: "duration_secs".into(), ..Default::default() },
                ColumnInfo { name: "wait_event".into(), ..Default::default() },
                ColumnInfo { name: "client_addr".into(), ..Default::default() },
                ColumnInfo { name: "query".into(), ..Default::default() },
                ColumnInfo { name: "is_self".into(), ..Default::default() },
            ],
            rows: vec![
                vec![
                    Value::Int(1073815642),
                    Value::Text("etl_user".into()),
                    Value::Text("dev".into()),
                    Value::Text("Running".into()),
                    Value::Text("Query".into()),
                    Value::Float(4.5),
                    Value::Text(String::new()),
                    Value::Text(String::new()),
                    Value::Text("SELECT COUNT(*) FROM sales".into()),
                    Value::Bool(false),
                ],
                vec![
                    Value::Int(1073815699),
                    Value::Text("manta".into()),
                    Value::Text("dev".into()),
                    Value::Text("Done".into()),
                    Value::Text("Query".into()),
                    Value::Float(0.1),
                    Value::Text(String::new()),
                    Value::Text(String::new()),
                    Value::Text("SELECT * FROM stv_recents".into()),
                    Value::Bool(true),
                ],
            ],
            ..Default::default()
        };

        let sessions = REDSHIFT_DASHBOARD.parse_sessions(&res);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "1073815642");
        assert!(sessions[0].is_active);
        assert!(!sessions[0].is_self);
        assert!(!sessions[1].is_active);
        assert!(sessions[1].is_self);

        let metrics_res = QueryResult {
            rows: vec![vec![Value::Text(
                "PostgreSQL 8.0.2 on Redshift 1.0.71234".into(),
            )]],
            ..Default::default()
        };
        let status_res = QueryResult {
            rows: vec![
                vec![Value::Text("Tables".into()), Value::Int(18)],
                vec![Value::Text("Storage MB".into()), Value::Int(2048)],
                vec![Value::Text("In-flight".into()), Value::Int(1)],
            ],
            ..Default::default()
        };
        let metrics =
            REDSHIFT_DASHBOARD.parse_metrics(&sessions, Some(&metrics_res), Some(&status_res));
        assert_eq!(metrics.active_connections, 1);
        assert_eq!(metrics.total_connections, 2);
        assert_eq!(
            metrics.server_version.as_deref(),
            Some("PostgreSQL 8.0.2 on Redshift 1.0.71234")
        );
        assert_eq!(
            metrics.extra,
            vec![
                ("Tables".into(), "18".into()),
                ("Storage".into(), "2.0 GiB".into()),
                ("In-flight".into(), "1".into()),
            ]
        );
    }

    #[test]
    fn redshift_session_actions_maintenance_and_grants() {
        assert_eq!(
            build_session_action_sql(
                EngineKind::Redshift,
                SessionAction::CancelQuery,
                "1073815642"
            ),
            Some("CANCEL 1073815642;".into())
        );
        assert_eq!(
            build_session_action_sql(
                EngineKind::Redshift,
                SessionAction::TerminateSession,
                "1073815642"
            ),
            Some("SELECT pg_terminate_backend(1073815642);".into())
        );
        assert_eq!(
            build_session_action_sql(EngineKind::Redshift, SessionAction::CancelQuery, "bad;"),
            None
        );

        assert_eq!(
            build_maintenance_sql(
                EngineKind::Redshift,
                MaintenanceOp::Vacuum,
                &MaintenanceScope::Table("public.events".into()),
                "dev",
            )
            .unwrap(),
            r#"VACUUM "public"."events";"#
        );
        assert_eq!(
            build_maintenance_sql(
                EngineKind::Redshift,
                MaintenanceOp::Analyze,
                &MaintenanceScope::Database,
                "dev",
            )
            .unwrap(),
            "ANALYZE;"
        );
        assert!(
            build_maintenance_sql(
                EngineKind::Redshift,
                MaintenanceOp::VacuumAnalyze,
                &MaintenanceScope::Database,
                "dev",
            )
            .is_err()
        );

        let role = ServerRole {
            name: "bi_user".into(),
            host: None,
            can_login: true,
            is_superuser: false,
            can_create_db: false,
            can_create_role: false,
            connection_limit: None,
            missing_on: 0,
        };
        assert_eq!(
            REDSHIFT_DASHBOARD
                .build_grant_sql(
                    GrantAction::Grant,
                    &role,
                    GrantScopeKind::Table,
                    "dev",
                    Some("analytics.orders"),
                    "",
                    &[Privilege::Select],
                )
                .unwrap(),
            r#"GRANT SELECT ON TABLE "analytics"."orders" TO "bi_user";"#
        );
    }
}
