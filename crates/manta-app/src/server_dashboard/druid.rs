//! Apache Druid Server Dashboard dialect (`sys.tasks` for ingestion/MSQ tasks,
//! `sys.servers` and `sys.segments` for cluster metrics).

use crate::i18n::tr;
use crate::trf;
use manta_core::driver::QueryResult;

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    MaintenanceOp, MaintenanceScope, OpScopeKind, ServerMetrics, ServerSession, format_bytes,
    val_f64, val_non_empty_str, val_str, val_u64,
};

pub struct DruidDashboard;

pub(crate) static DRUID_DASHBOARD: DruidDashboard = DruidDashboard;

fn col_idx(result: &QueryResult, candidates: &[&str]) -> Option<usize> {
    candidates.iter().find_map(|name| {
        result
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    })
}

impl DashboardDialect for DruidDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        false
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                task_id AS id, \
                COALESCE(datasource, '') AS database_name, \
                status AS state, \
                \"type\" AS command, \
                duration / 1000.0 AS duration_secs, \
                location AS client_addr, \
                COALESCE(error_msg, group_id, '') AS query \
             FROM sys.tasks \
             ORDER BY created_time DESC \
             LIMIT 200",
        )
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                COUNT(*) AS total_servers, \
                SUM(CASE WHEN LOWER(server_type) = 'historical' THEN 1 ELSE 0 END) AS historicals, \
                SUM(CASE WHEN LOWER(server_type) = 'broker' THEN 1 ELSE 0 END) AS brokers, \
                SUM(curr_size) AS used_bytes, \
                SUM(max_size) AS max_bytes \
             FROM sys.servers",
        )
    }

    fn optional_status_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                COUNT(*) AS total_segments, \
                SUM(CASE WHEN is_available = 1 THEN 1 ELSE 0 END) AS available_segments, \
                SUM(\"size\") AS segment_bytes, \
                SUM(num_rows) AS total_rows \
             FROM sys.segments",
        )
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        let named = !result.columns.is_empty();
        let i_id = if named {
            col_idx(result, &["id", "task_id"])
        } else {
            Some(0)
        };
        let i_db = if named {
            col_idx(result, &["database_name", "datasource"])
        } else {
            Some(1)
        };
        let i_state = if named {
            col_idx(result, &["state", "status", "runner_status"])
        } else {
            Some(2)
        };
        let i_cmd = if named {
            col_idx(result, &["command", "type"])
        } else {
            Some(3)
        };
        let i_dur_secs = if named {
            col_idx(result, &["duration_secs"])
        } else {
            Some(4)
        };
        let i_dur_ms = if named {
            col_idx(result, &["duration"])
        } else {
            None
        };
        let i_addr = if named {
            col_idx(result, &["client_addr", "location"])
        } else {
            Some(5)
        };
        let i_query = if named {
            col_idx(result, &["query", "error_msg", "group_id"])
        } else {
            Some(6)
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
                let is_active = !matches!(
                    state_upper.as_str(),
                    "SUCCESS" | "FAILED" | "COMPLETE" | "IDLE" | "NONE"
                );
                let duration_secs = i_dur_secs
                    .and_then(|i| val_f64(row, i))
                    .or_else(|| i_dur_ms.and_then(|i| val_f64(row, i)).map(|ms| ms / 1000.0))
                    .filter(|d| *d >= 0.0);
                Some(ServerSession {
                    id,
                    user: String::new(),
                    database: i_db.map(|i| val_str(row, i)).unwrap_or_default(),
                    state,
                    command: i_cmd
                        .and_then(|i| val_non_empty_str(row, i))
                        .unwrap_or_else(|| "Task".to_string()),
                    duration_secs,
                    wait_event: None,
                    client_addr: i_addr.and_then(|i| val_non_empty_str(row, i)),
                    query: i_query.map(|i| val_str(row, i)).unwrap_or_default(),
                    is_self: false,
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
            let i_servers = if named {
                col_idx(prim, &["total_servers"])
            } else {
                Some(0)
            };
            let i_hist = if named {
                col_idx(prim, &["historicals"])
            } else {
                Some(1)
            };
            let i_brokers = if named {
                col_idx(prim, &["brokers"])
            } else {
                Some(2)
            };
            let i_used = if named {
                col_idx(prim, &["used_bytes"])
            } else {
                Some(3)
            };
            let i_max = if named {
                col_idx(prim, &["max_bytes"])
            } else {
                Some(4)
            };

            if let Some(n) = i_servers.and_then(|i| val_u64(row, i)) {
                metrics.extra.push((tr("Servers").into(), n.to_string()));
            }
            if let Some(h) = i_hist.and_then(|i| val_u64(row, i)) {
                metrics.extra.push((tr("Historicals").into(), h.to_string()));
            }
            if let Some(b) = i_brokers.and_then(|i| val_u64(row, i)) {
                metrics.extra.push((tr("Brokers").into(), b.to_string()));
            }
            match (
                i_used.and_then(|i| val_u64(row, i)),
                i_max.and_then(|i| val_u64(row, i)),
            ) {
                (Some(used), Some(max)) if max > 0 => {
                    metrics.extra.push((
                        tr("Storage").into(),
                        format!("{} / {}", format_bytes(used), format_bytes(max)),
                    ));
                }
                (Some(used), _) => {
                    metrics.extra.push((tr("Storage").into(), format_bytes(used)));
                }
                _ => {}
            }
        }

        if let Some(st) = status
            && let Some(row) = st.rows.first()
        {
            let named = !st.columns.is_empty();
            let i_total = if named {
                col_idx(st, &["total_segments"])
            } else {
                Some(0)
            };
            let i_avail = if named {
                col_idx(st, &["available_segments"])
            } else {
                Some(1)
            };
            let i_bytes = if named {
                col_idx(st, &["segment_bytes"])
            } else {
                Some(2)
            };
            let i_rows = if named {
                col_idx(st, &["total_rows"])
            } else {
                Some(3)
            };

            match (
                i_avail.and_then(|i| val_u64(row, i)),
                i_total.and_then(|i| val_u64(row, i)),
            ) {
                (Some(a), Some(t)) => metrics.extra.push((tr("Segments").into(), format!("{a}/{t}"))),
                (None, Some(t)) => metrics.extra.push((tr("Segments").into(), t.to_string())),
                _ => {}
            }
            if let Some(bytes) = i_bytes.and_then(|i| val_u64(row, i)) {
                metrics
                    .extra
                    .push((tr("Segment size").into(), format_bytes(bytes)));
            }
            if let Some(rows) = i_rows.and_then(|i| val_u64(row, i)) {
                metrics.extra.push((tr("Total rows").into(), rows.to_string()));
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
        Err(trf!("{operation} is not supported on this engine.", operation = op.label()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_dashboard::SessionAction;
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, QueryResult, Value};

    #[test]
    fn druid_dashboard_queries_classify_as_read_and_parse_tasks_and_cluster_metrics() {
        assert!(DRUID_DASHBOARD.supports_sessions());
        assert!(!DRUID_DASHBOARD.supports_users_roles());
        assert!(DRUID_DASHBOARD.available_ops().is_empty());
        assert_eq!(
            DRUID_DASHBOARD.build_session_action_sql(SessionAction::CancelQuery, "task-1"),
            None
        );

        let sess_sql = DRUID_DASHBOARD.sessions_query().expect("sessions_query");
        assert!(sess_sql.contains("sys.tasks"), "{sess_sql}");
        assert_eq!(
            QueryClassifier::classify(EngineKind::Druid, sess_sql).kind,
            StatementKind::Read
        );

        let metrics_sql = DRUID_DASHBOARD.metrics_query().expect("metrics_query");
        assert!(metrics_sql.contains("sys.servers"), "{metrics_sql}");
        assert_eq!(
            QueryClassifier::classify(EngineKind::Druid, metrics_sql).kind,
            StatementKind::Read
        );

        let status_sql = DRUID_DASHBOARD
            .optional_status_query()
            .expect("optional_status_query");
        assert!(status_sql.contains("sys.segments"), "{status_sql}");
        assert_eq!(
            QueryClassifier::classify(EngineKind::Druid, status_sql).kind,
            StatementKind::Read
        );

        let tasks_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "task_id".into(), ..Default::default() },
                ColumnInfo { name: "datasource".into(), ..Default::default() },
                ColumnInfo { name: "status".into(), ..Default::default() },
                ColumnInfo { name: "type".into(), ..Default::default() },
                ColumnInfo { name: "duration".into(), ..Default::default() },
                ColumnInfo { name: "location".into(), ..Default::default() },
                ColumnInfo { name: "group_id".into(), ..Default::default() },
            ],
            rows: vec![
                vec![
                    Value::Text("query-controller-1".into()),
                    Value::Text("wikipedia".into()),
                    Value::Text("RUNNING".into()),
                    Value::Text("query_controller".into()),
                    Value::Int(-1),
                    Value::Text("127.0.0.1:8100".into()),
                    Value::Text("group-1".into()),
                ],
                vec![
                    Value::Text("index-parallel-2".into()),
                    Value::Text("events".into()),
                    Value::Text("SUCCESS".into()),
                    Value::Text("index_parallel".into()),
                    Value::Int(14000),
                    Value::Text("127.0.0.1:8101".into()),
                    Value::Text("group-2".into()),
                ],
            ],
            ..Default::default()
        };
        let sessions = DRUID_DASHBOARD.parse_sessions(&tasks_res);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "query-controller-1");
        assert_eq!(sessions[0].database, "wikipedia");
        assert_eq!(sessions[0].state, "RUNNING");
        assert_eq!(sessions[0].command, "query_controller");
        assert_eq!(sessions[0].duration_secs, None);
        assert_eq!(sessions[0].client_addr.as_deref(), Some("127.0.0.1:8100"));
        assert!(sessions[0].is_active);
        assert_eq!(sessions[1].duration_secs, Some(14.0));
        assert!(!sessions[1].is_active);

        let servers_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "total_servers".into(), ..Default::default() },
                ColumnInfo { name: "historicals".into(), ..Default::default() },
                ColumnInfo { name: "brokers".into(), ..Default::default() },
                ColumnInfo { name: "used_bytes".into(), ..Default::default() },
                ColumnInfo { name: "max_bytes".into(), ..Default::default() },
            ],
            rows: vec![vec![
                Value::Int(5),
                Value::Int(2),
                Value::Int(1),
                Value::Int(2 * 1024 * 1024),
                Value::Int(8 * 1024 * 1024),
            ]],
            ..Default::default()
        };
        let segments_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "total_segments".into(), ..Default::default() },
                ColumnInfo { name: "available_segments".into(), ..Default::default() },
                ColumnInfo { name: "segment_bytes".into(), ..Default::default() },
                ColumnInfo { name: "total_rows".into(), ..Default::default() },
            ],
            rows: vec![vec![
                Value::Int(42),
                Value::Int(40),
                Value::Int(1024 * 1024),
                Value::Int(500_000),
            ]],
            ..Default::default()
        };
        let metrics =
            DRUID_DASHBOARD.parse_metrics(&sessions, Some(&servers_res), Some(&segments_res));
        assert_eq!(metrics.active_connections, 1);
        assert_eq!(metrics.total_connections, 2);
        assert_eq!(
            metrics.extra,
            vec![
                ("Servers".into(), "5".into()),
                ("Historicals".into(), "2".into()),
                ("Brokers".into(), "1".into()),
                ("Storage".into(), "2.0 MiB / 8.0 MiB".into()),
                ("Segments".into(), "40/42".into()),
                ("Segment size".into(), "1.0 MiB".into()),
                ("Total rows".into(), "500000".into()),
            ]
        );
    }
}
