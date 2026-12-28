//! Databricks SQL Server Dashboard dialect (`system.query.history` and current catalog/version).

use crate::i18n::tr;
use crate::trf;
use manta_core::driver::QueryResult;

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    MaintenanceOp, MaintenanceScope, OpScopeKind, ServerMetrics, ServerSession, val_bool, val_f64,
    val_non_empty_str, val_str,
};

pub struct DatabricksDashboard;

pub(crate) static DATABRICKS_DASHBOARD: DatabricksDashboard = DatabricksDashboard;

fn col_idx(result: &QueryResult, candidates: &[&str]) -> Option<usize> {
    candidates.iter().find_map(|name| {
        result
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    })
}

impl DashboardDialect for DatabricksDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        false
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                statement_id AS id, \
                executed_by AS username, \
                COALESCE(compute.warehouse_id, '') AS database_name, \
                execution_status AS state, \
                COALESCE(statement_type, 'QUERY') AS command, \
                total_duration_ms / 1000.0 AS duration_secs, \
                statement_text AS query, \
                (statement_text LIKE '%system.query.history%') AS is_self \
             FROM system.query.history \
             ORDER BY start_time DESC \
             LIMIT 100",
        )
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                current_version() AS server_version, \
                current_catalog() AS catalog",
        )
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        let named = !result.columns.is_empty();
        let i_id = if named {
            col_idx(result, &["id", "statement_id"])
        } else {
            Some(0)
        };
        let i_user = if named {
            col_idx(result, &["username", "executed_by"])
        } else {
            Some(1)
        };
        let i_db = if named {
            col_idx(result, &["database_name", "warehouse_id"])
        } else {
            Some(2)
        };
        let i_state = if named {
            col_idx(result, &["state", "execution_status"])
        } else {
            Some(3)
        };
        let i_cmd = if named {
            col_idx(result, &["command", "statement_type"])
        } else {
            Some(4)
        };
        let i_dur = if named {
            col_idx(result, &["duration_secs", "total_duration_ms"])
        } else {
            Some(5)
        };
        let i_query = if named {
            col_idx(result, &["query", "statement_text"])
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
                let is_active = matches!(state_upper.as_str(), "PENDING" | "RUNNING" | "QUEUED");
                let query = i_query.map(|i| val_str(row, i)).unwrap_or_default();
                let is_self = i_self
                    .map(|i| val_bool(row, i))
                    .unwrap_or_else(|| query.contains("system.query.history"));
                Some(ServerSession {
                    id,
                    user: i_user.map(|i| val_str(row, i)).unwrap_or_default(),
                    database: i_db.map(|i| val_str(row, i)).unwrap_or_default(),
                    state,
                    command: i_cmd
                        .and_then(|i| val_non_empty_str(row, i))
                        .unwrap_or_else(|| "QUERY".to_string()),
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
            let i_cat = if named {
                col_idx(prim, &["catalog"])
            } else {
                Some(1)
            };
            metrics.server_version = i_ver.and_then(|i| val_non_empty_str(row, i));
            if let Some(cat) = i_cat.and_then(|i| val_non_empty_str(row, i)) {
                metrics.extra.push((tr("Catalog").into(), cat));
            }
        }
        metrics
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
        Err(trf!("{operation} is not supported on Databricks.", operation = op.label()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, Value};

    #[test]
    fn databricks_dashboard_queries_are_read_only_and_parse_history_and_metrics() {
        assert!(DATABRICKS_DASHBOARD.supports_sessions());
        assert!(!DATABRICKS_DASHBOARD.supports_users_roles());
        assert!(DATABRICKS_DASHBOARD.available_ops().is_empty());
        assert_eq!(
            DATABRICKS_DASHBOARD
                .build_session_action_sql(super::super::SessionAction::CancelQuery, "stmt-1"),
            None
        );

        let sess_sql = DATABRICKS_DASHBOARD.sessions_query().unwrap();
        let metrics_sql = DATABRICKS_DASHBOARD.metrics_query().unwrap();
        assert_eq!(
            QueryClassifier::classify(EngineKind::Databricks, sess_sql).kind,
            StatementKind::Read,
            "{sess_sql}"
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Databricks, metrics_sql).kind,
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
                    Value::Text("01ef-abcd-1234".into()),
                    Value::Text("user@example.com".into()),
                    Value::Text("wh-123".into()),
                    Value::Text("RUNNING".into()),
                    Value::Text("SELECT".into()),
                    Value::Float(2.5),
                    Value::Text("SELECT * FROM main.default.orders".into()),
                    Value::Bool(false),
                ],
                vec![
                    Value::Text("01ef-abcd-5678".into()),
                    Value::Text("manta@example.com".into()),
                    Value::Text("wh-123".into()),
                    Value::Text("FINISHED".into()),
                    Value::Text("SELECT".into()),
                    Value::Float(0.2),
                    Value::Text("SELECT * FROM system.query.history".into()),
                    Value::Bool(true),
                ],
            ],
            ..Default::default()
        };
        let sessions = DATABRICKS_DASHBOARD.parse_sessions(&res);
        assert_eq!(sessions.len(), 2);
        assert!(sessions[0].is_active);
        assert!(!sessions[1].is_active);
        assert!(sessions[1].is_self);

        let metrics_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "server_version".into(), ..Default::default() },
                ColumnInfo { name: "catalog".into(), ..Default::default() },
            ],
            rows: vec![vec![
                Value::Text("2024.40".into()),
                Value::Text("main".into()),
            ]],
            ..Default::default()
        };
        let metrics = DATABRICKS_DASHBOARD.parse_metrics(&sessions, Some(&metrics_res), None);
        assert_eq!(metrics.active_connections, 1);
        assert_eq!(metrics.total_connections, 2);
        assert_eq!(metrics.server_version.as_deref(), Some("2024.40"));
        assert_eq!(metrics.extra, vec![("Catalog".into(), "main".into())]);
    }
}
