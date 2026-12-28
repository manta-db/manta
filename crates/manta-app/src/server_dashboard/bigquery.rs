//! Google BigQuery Server Dashboard dialect (`INFORMATION_SCHEMA.JOBS_BY_PROJECT`).

use crate::i18n::tr;
use crate::trf;
use manta_core::driver::QueryResult;

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    MaintenanceOp, MaintenanceScope, OpScopeKind, ServerMetrics, ServerSession, format_bytes,
    val_bool, val_f64, val_non_empty_str, val_str, val_u64,
};

pub struct BigQueryDashboard;

pub(crate) static BIGQUERY_DASHBOARD: BigQueryDashboard = BigQueryDashboard;

fn col_idx(result: &QueryResult, candidates: &[&str]) -> Option<usize> {
    candidates.iter().find_map(|name| {
        result
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    })
}

impl DashboardDialect for BigQueryDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        false
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                job_id AS id, \
                user_email AS username, \
                project_id AS database_name, \
                state, \
                COALESCE(statement_type, job_type, 'QUERY') AS command, \
                TIMESTAMP_DIFF(COALESCE(end_time, CURRENT_TIMESTAMP()), start_time, MILLISECOND) / 1000.0 AS duration_secs, \
                COALESCE(query, '') AS query, \
                CONTAINS_SUBSTR(COALESCE(query, ''), 'JOBS_BY_PROJECT') AS is_self \
             FROM INFORMATION_SCHEMA.JOBS_BY_PROJECT \
             WHERE creation_time > TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 1 DAY) \
             ORDER BY creation_time DESC \
             LIMIT 100",
        )
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                COUNT(*) AS total_jobs_24h, \
                COALESCE(SUM(total_bytes_billed), 0) AS bytes_billed_24h, \
                COALESCE(SUM(total_slot_ms), 0) AS slot_ms_24h \
             FROM INFORMATION_SCHEMA.JOBS_BY_PROJECT \
             WHERE creation_time > TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 1 DAY)",
        )
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        let named = !result.columns.is_empty();
        let i_id = if named {
            col_idx(result, &["id", "job_id"])
        } else {
            Some(0)
        };
        let i_user = if named {
            col_idx(result, &["username", "user_email"])
        } else {
            Some(1)
        };
        let i_db = if named {
            col_idx(result, &["database_name", "project_id"])
        } else {
            Some(2)
        };
        let i_state = if named {
            col_idx(result, &["state"])
        } else {
            Some(3)
        };
        let i_cmd = if named {
            col_idx(result, &["command", "statement_type", "job_type"])
        } else {
            Some(4)
        };
        let i_dur = if named {
            col_idx(result, &["duration_secs"])
        } else {
            Some(5)
        };
        let i_query = if named {
            col_idx(result, &["query"])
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
                let is_active = matches!(state_upper.as_str(), "PENDING" | "RUNNING");
                let query = i_query.map(|i| val_str(row, i)).unwrap_or_default();
                let is_self = i_self
                    .map(|i| val_bool(row, i))
                    .unwrap_or_else(|| query.contains("JOBS_BY_PROJECT"));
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
            let i_jobs = if named {
                col_idx(prim, &["total_jobs_24h"])
            } else {
                Some(0)
            };
            let i_bytes = if named {
                col_idx(prim, &["bytes_billed_24h"])
            } else {
                Some(1)
            };
            let i_slots = if named {
                col_idx(prim, &["slot_ms_24h"])
            } else {
                Some(2)
            };
            if let Some(jobs) = i_jobs.and_then(|i| val_u64(row, i)) {
                metrics.extra.push((tr("Jobs (24h)").into(), jobs.to_string()));
            }
            if let Some(bytes) = i_bytes.and_then(|i| val_u64(row, i)) {
                metrics
                    .extra
                    .push((tr("Bytes billed (24h)").into(), format_bytes(bytes)));
            }
            if let Some(slots) = i_slots.and_then(|i| val_u64(row, i)) {
                metrics
                    .extra
                    .push((tr("Slot ms (24h)").into(), slots.to_string()));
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
        Err(trf!("{operation} is not supported on BigQuery.", operation = op.label()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, Value};

    #[test]
    fn bigquery_dashboard_queries_are_read_only_and_parse_jobs_and_metrics() {
        assert!(BIGQUERY_DASHBOARD.supports_sessions());
        assert!(!BIGQUERY_DASHBOARD.supports_users_roles());
        assert!(BIGQUERY_DASHBOARD.available_ops().is_empty());
        assert_eq!(
            BIGQUERY_DASHBOARD.build_session_action_sql(super::super::SessionAction::CancelQuery, "job_1"),
            None
        );

        let sess_sql = BIGQUERY_DASHBOARD.sessions_query().unwrap();
        let metrics_sql = BIGQUERY_DASHBOARD.metrics_query().unwrap();
        assert_eq!(
            QueryClassifier::classify(EngineKind::BigQuery, sess_sql).kind,
            StatementKind::Read,
            "{sess_sql}"
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::BigQuery, metrics_sql).kind,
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
                    Value::Text("bquxjob_1".into()),
                    Value::Text("analyst@example.com".into()),
                    Value::Text("my-project".into()),
                    Value::Text("RUNNING".into()),
                    Value::Text("SELECT".into()),
                    Value::Float(1.5),
                    Value::Text("SELECT count(*) FROM `ds.events`".into()),
                    Value::Bool(false),
                ],
                vec![
                    Value::Text("bquxjob_2".into()),
                    Value::Text("manta@example.com".into()),
                    Value::Text("my-project".into()),
                    Value::Text("DONE".into()),
                    Value::Text("SELECT".into()),
                    Value::Float(0.4),
                    Value::Text("SELECT * FROM INFORMATION_SCHEMA.JOBS_BY_PROJECT".into()),
                    Value::Bool(true),
                ],
            ],
            ..Default::default()
        };
        let sessions = BIGQUERY_DASHBOARD.parse_sessions(&res);
        assert_eq!(sessions.len(), 2);
        assert!(sessions[0].is_active);
        assert!(!sessions[1].is_active);
        assert!(sessions[1].is_self);

        let metrics_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "total_jobs_24h".into(), ..Default::default() },
                ColumnInfo { name: "bytes_billed_24h".into(), ..Default::default() },
                ColumnInfo { name: "slot_ms_24h".into(), ..Default::default() },
            ],
            rows: vec![vec![
                Value::Int(42),
                Value::Int(2048),
                Value::Int(12000),
            ]],
            ..Default::default()
        };
        let metrics = BIGQUERY_DASHBOARD.parse_metrics(&sessions, Some(&metrics_res), None);
        assert_eq!(metrics.active_connections, 1);
        assert_eq!(metrics.total_connections, 2);
        assert_eq!(
            metrics.extra,
            vec![
                ("Jobs (24h)".into(), "42".into()),
                ("Bytes billed (24h)".into(), "2.0 KiB".into()),
                ("Slot ms (24h)".into(), "12000".into()),
            ]
        );
    }
}
