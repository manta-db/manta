//! Snowflake Server Dashboard dialect (`INFORMATION_SCHEMA.QUERY_HISTORY`, session context
//! metrics, and strictly validated `SELECT SYSTEM$CANCEL_QUERY('<query_id>')`).

use crate::i18n::tr;
use crate::trf;
use manta_core::driver::QueryResult;

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    MaintenanceOp, MaintenanceScope, OpScopeKind, ServerMetrics, ServerSession, SessionAction,
    val_bool, val_f64, val_non_empty_str, val_str,
};

pub struct SnowflakeDashboard;

pub(crate) static SNOWFLAKE_DASHBOARD: SnowflakeDashboard = SnowflakeDashboard;

/// Strictly validates a Snowflake `query_id` (UUID / ASCII identifier) before embedding it in
/// `SELECT SYSTEM$CANCEL_QUERY('<id>')`.
fn validate_snowflake_query_id(id: &str) -> Option<&str> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        .then_some(trimmed)
}

fn col_idx(result: &QueryResult, candidates: &[&str]) -> Option<usize> {
    candidates.iter().find_map(|name| {
        result
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    })
}

impl DashboardDialect for SnowflakeDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        // `SHOW ROLES` / `SHOW GRANTS` are not classified as Read by sqlparser 0.64,
        // and `SNOWFLAKE.ACCOUNT_USAGE.ROLES` requires ACCOUNTADMIN privileges.
        false
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                QUERY_ID AS id, \
                USER_NAME AS username, \
                COALESCE(DATABASE_NAME, '') AS database_name, \
                EXECUTION_STATUS AS state, \
                COALESCE(QUERY_TYPE, 'Query') AS command, \
                TOTAL_ELAPSED_TIME / 1000.0 AS duration_secs, \
                QUERY_TEXT AS query, \
                (QUERY_TEXT LIKE '%QUERY_HISTORY%') AS is_self \
             FROM TABLE(INFORMATION_SCHEMA.QUERY_HISTORY(RESULT_LIMIT => 100)) \
             ORDER BY START_TIME DESC \
             LIMIT 100",
        )
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                CURRENT_VERSION() AS server_version, \
                CURRENT_WAREHOUSE() AS warehouse, \
                CURRENT_ROLE() AS role",
        )
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        let named = !result.columns.is_empty();
        let i_id = if named {
            col_idx(result, &["id", "query_id"])
        } else {
            Some(0)
        };
        let i_user = if named {
            col_idx(result, &["username", "user_name"])
        } else {
            Some(1)
        };
        let i_db = if named {
            col_idx(result, &["database_name"])
        } else {
            Some(2)
        };
        let i_state = if named {
            col_idx(result, &["state", "execution_status"])
        } else {
            Some(3)
        };
        let i_cmd = if named {
            col_idx(result, &["command", "query_type"])
        } else {
            Some(4)
        };
        let i_dur = if named {
            col_idx(result, &["duration_secs", "total_elapsed_time"])
        } else {
            Some(5)
        };
        let i_query = if named {
            col_idx(result, &["query", "query_text"])
        } else {
            Some(6)
        };
        let i_self = if named {
            col_idx(result, &["is_self"])
        } else {
            Some(7)
        };

        result
            .rows
            .iter()
            .filter_map(|row| {
                let id = i_id.and_then(|i| val_non_empty_str(row, i))?;
                let state = i_state
                    .and_then(|i| val_non_empty_str(row, i))
                    .unwrap_or_else(|| "RUNNING".to_string());
                let state_upper = state.to_ascii_uppercase();
                let is_active = matches!(
                    state_upper.as_str(),
                    "RUNNING" | "QUEUED" | "BLOCKED" | "RESUMING_WAREHOUSE"
                );
                let query = i_query.map(|i| val_str(row, i)).unwrap_or_default();
                let is_self = i_self
                    .map(|i| val_bool(row, i))
                    .unwrap_or_else(|| query.contains("QUERY_HISTORY"));
                Some(ServerSession {
                    id,
                    user: i_user.map(|i| val_str(row, i)).unwrap_or_default(),
                    database: i_db.map(|i| val_str(row, i)).unwrap_or_default(),
                    state,
                    command: i_cmd
                        .and_then(|i| val_non_empty_str(row, i))
                        .unwrap_or_else(|| "Query".to_string()),
                    duration_secs: i_dur.and_then(|i| val_f64(row, i)).map(|d| d.max(0.0)),
                    wait_event: None,
                    client_addr: None,
                    query,
                    is_self,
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
        if let Some(prim) = primary
            && let Some(row) = prim.rows.first()
        {
            let named = !prim.columns.is_empty();
            let i_ver = if named {
                col_idx(prim, &["server_version"])
            } else {
                Some(0)
            };
            let i_wh = if named {
                col_idx(prim, &["warehouse"])
            } else {
                Some(1)
            };
            let i_role = if named {
                col_idx(prim, &["role"])
            } else {
                Some(2)
            };
            metrics.server_version = i_ver.and_then(|i| val_non_empty_str(row, i));
            if let Some(wh) = i_wh.and_then(|i| val_non_empty_str(row, i)) {
                metrics.extra.push((tr("Warehouse").into(), wh));
            }
            if let Some(role) = i_role.and_then(|i| val_non_empty_str(row, i)) {
                metrics.extra.push((tr("Role").into(), role));
            }
        }
        metrics
    }

    fn build_session_action_sql(&self, action: SessionAction, id: &str) -> Option<String> {
        let safe_id = validate_snowflake_query_id(id)?;
        match action {
            SessionAction::CancelQuery | SessionAction::TerminateSession => {
                Some(format!("SELECT SYSTEM$CANCEL_QUERY('{safe_id}');"))
            }
        }
    }

    fn available_ops(&self) -> &'static [MaintenanceOp] {
        &[]
    }

    fn maintenance_scope_kind(&self, _op: MaintenanceOp) -> OpScopeKind {
        OpScopeKind::DatabaseOnly
    }

    fn build_maintenance_sql(
        &self,
        op: MaintenanceOp,
        _scope: &MaintenanceScope,
        _database: &str,
    ) -> Result<String, String> {
        Err(trf!("{operation} is not supported on Snowflake.", operation = op.label()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, Value};

    #[test]
    fn snowflake_dashboard_queries_are_read_only_and_parse_sessions_and_metrics() {
        assert!(SNOWFLAKE_DASHBOARD.supports_sessions());
        assert!(!SNOWFLAKE_DASHBOARD.supports_users_roles());
        assert!(SNOWFLAKE_DASHBOARD.available_ops().is_empty());

        let sess_sql = SNOWFLAKE_DASHBOARD.sessions_query().unwrap();
        let metrics_sql = SNOWFLAKE_DASHBOARD.metrics_query().unwrap();
        assert_eq!(
            QueryClassifier::classify(EngineKind::Snowflake, sess_sql).kind,
            StatementKind::Read,
            "{sess_sql}"
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Snowflake, metrics_sql).kind,
            StatementKind::Read,
            "{metrics_sql}"
        );

        let res = QueryResult {
            columns: vec![
                ColumnInfo { name: "id".into(), ..Default::default() },
                ColumnInfo { name: "username".into(), ..Default::default() },
                ColumnInfo { name: "database_name".into(), ..Default::default() },
                ColumnInfo { name: "state".into(), ..Default::default() },
                ColumnInfo { name: "command".into(), ..Default::default() },
                ColumnInfo { name: "duration_secs".into(), ..Default::default() },
                ColumnInfo { name: "query".into(), ..Default::default() },
                ColumnInfo { name: "is_self".into(), ..Default::default() },
            ],
            rows: vec![
                vec![
                    Value::Text("01b2c3d4-0001-0002-0000-000000000001".into()),
                    Value::Text("ALICE".into()),
                    Value::Text("ANALYTICS".into()),
                    Value::Text("RUNNING".into()),
                    Value::Text("SELECT".into()),
                    Value::Float(4.2),
                    Value::Text("SELECT * FROM ORDERS".into()),
                    Value::Bool(false),
                ],
                vec![
                    Value::Text("01b2c3d4-0001-0002-0000-000000000002".into()),
                    Value::Text("MANTA".into()),
                    Value::Text("ANALYTICS".into()),
                    Value::Text("SUCCESS".into()),
                    Value::Text("SELECT".into()),
                    Value::Float(0.1),
                    Value::Text("SELECT * FROM TABLE(INFORMATION_SCHEMA.QUERY_HISTORY())".into()),
                    Value::Bool(true),
                ],
            ],
            ..Default::default()
        };
        let sessions = SNOWFLAKE_DASHBOARD.parse_sessions(&res);
        assert_eq!(sessions.len(), 2);
        assert!(sessions[0].is_active);
        assert!(!sessions[0].is_self);
        assert!(!sessions[1].is_active);
        assert!(sessions[1].is_self);

        let metrics_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "server_version".into(), ..Default::default() },
                ColumnInfo { name: "warehouse".into(), ..Default::default() },
                ColumnInfo { name: "role".into(), ..Default::default() },
            ],
            rows: vec![vec![
                Value::Text("8.42.1".into()),
                Value::Text("COMPUTE_WH".into()),
                Value::Text("ANALYST".into()),
            ]],
            ..Default::default()
        };
        let metrics = SNOWFLAKE_DASHBOARD.parse_metrics(&sessions, Some(&metrics_res), None);
        assert_eq!(metrics.active_connections, 1);
        assert_eq!(metrics.total_connections, 2);
        assert_eq!(metrics.server_version.as_deref(), Some("8.42.1"));
        assert_eq!(
            metrics.extra,
            vec![
                ("Warehouse".into(), "COMPUTE_WH".into()),
                ("Role".into(), "ANALYST".into()),
            ]
        );
    }

    #[test]
    fn snowflake_cancel_query_validates_query_id_strictly() {
        let valid = "01b2c3d4-0001-0002-0000-000000000001";
        let sql = SNOWFLAKE_DASHBOARD
            .build_session_action_sql(SessionAction::CancelQuery, valid)
            .expect("valid UUID");
        assert_eq!(sql, format!("SELECT SYSTEM$CANCEL_QUERY('{valid}');"));
        assert_eq!(
            QueryClassifier::classify(EngineKind::Snowflake, &sql).kind,
            StatementKind::Write
        );

        for bad in ["", "   ", "a' OR '1'='1", "a'; DROP TABLE t; --", "bad id", "a/b", "a\nb", "ünicode"] {
            assert_eq!(
                SNOWFLAKE_DASHBOARD.build_session_action_sql(SessionAction::CancelQuery, bad),
                None,
                "unsafe query_id {bad:?} must be rejected"
            );
        }
    }
}
