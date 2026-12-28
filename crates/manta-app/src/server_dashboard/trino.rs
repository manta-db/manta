//! Trino and Presto Server Dashboard dialect (`system.runtime.queries`, `system.runtime.nodes`,
//! and safe `CALL system.runtime.kill_query('<query_id>')`).

use crate::i18n::tr;
use crate::trf;
use manta_core::driver::QueryResult;

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    MaintenanceOp, MaintenanceScope, OpScopeKind, ServerMetrics, ServerSession, SessionAction,
    val_bool, val_f64, val_non_empty_str, val_str, val_u64,
};

pub struct TrinoDashboard;

pub(crate) static TRINO_DASHBOARD: TrinoDashboard = TrinoDashboard;

/// Strictly validates a Trino/Presto `query_id` before embedding it into
/// `CALL system.runtime.kill_query('<id>')`.
///
/// Real Trino/Presto query IDs have the form `YYYYMMDD_HHMMSS_NNNNN_xxxxx` (ASCII alphanumerics
/// and `_`, plus `-` for synthetic/test IDs). Rejecting any quote, backslash, space, semicolon,
/// control character, or non-ASCII character guarantees zero SQL injection surface.
fn validate_trino_query_id(id: &str) -> Option<&str> {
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

impl DashboardDialect for TrinoDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        false
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                query_id AS id, \
                \"user\" AS username, \
                COALESCE(source, '') AS database_name, \
                state, \
                COALESCE(source, 'Query') AS command, \
                date_diff('millisecond', CAST(created AS TIMESTAMP WITH TIME ZONE), current_timestamp) / 1000.0 AS duration_secs, \
                query, \
                (query LIKE '%system.runtime.queries%') AS is_self \
             FROM system.runtime.queries \
             WHERE state IN ('QUEUED', 'WAITING_FOR_RESOURCES', 'DISPATCHING', 'PLANNING', 'STARTING', 'RUNNING', 'FINISHING') \
             ORDER BY created DESC \
             LIMIT 200",
        )
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                MAX(CASE WHEN coordinator THEN node_version END) AS server_version, \
                COUNT(*) AS total_nodes, \
                SUM(CASE WHEN LOWER(state) = 'active' THEN 1 ELSE 0 END) AS active_nodes, \
                SUM(CASE WHEN coordinator THEN 1 ELSE 0 END) AS coordinator_nodes \
             FROM system.runtime.nodes",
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
            col_idx(result, &["username", "user"])
        } else {
            Some(1)
        };
        let i_db = if named {
            col_idx(result, &["database_name", "catalog", "source"])
        } else {
            Some(2)
        };
        let i_state = if named {
            col_idx(result, &["state"])
        } else {
            Some(3)
        };
        let i_cmd = if named {
            col_idx(result, &["command", "source"])
        } else {
            Some(4)
        };
        let i_dur = if named {
            col_idx(result, &["duration_secs", "elapsed_secs"])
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
                let is_active = !matches!(
                    state_upper.as_str(),
                    "FINISHED" | "FAILED" | "CANCELED" | "CANCELLED" | "IDLE"
                );
                let command = i_cmd
                    .and_then(|i| val_non_empty_str(row, i))
                    .unwrap_or_else(|| "Query".to_string());
                let query = i_query.map(|i| val_str(row, i)).unwrap_or_default();
                let is_self = i_self
                    .map(|i| val_bool(row, i))
                    .unwrap_or_else(|| query.contains("system.runtime.queries"));
                Some(ServerSession {
                    id,
                    user: i_user.map(|i| val_str(row, i)).unwrap_or_default(),
                    database: i_db.map(|i| val_str(row, i)).unwrap_or_default(),
                    state,
                    command,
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
                col_idx(prim, &["server_version", "node_version"])
            } else {
                Some(0)
            };
            let i_total = if named {
                col_idx(prim, &["total_nodes"])
            } else {
                Some(1)
            };
            let i_active = if named {
                col_idx(prim, &["active_nodes"])
            } else {
                Some(2)
            };
            let i_coord = if named {
                col_idx(prim, &["coordinator_nodes"])
            } else {
                Some(3)
            };

            metrics.server_version = i_ver.and_then(|i| val_non_empty_str(row, i));
            let total = i_total.and_then(|i| val_u64(row, i));
            let active = i_active.and_then(|i| val_u64(row, i));
            match (active, total) {
                (Some(a), Some(t)) => metrics.extra.push((tr("Active nodes").into(), format!("{a}/{t}"))),
                (Some(a), None) => metrics.extra.push((tr("Active nodes").into(), a.to_string())),
                (None, Some(t)) => metrics.extra.push((tr("Nodes").into(), t.to_string())),
                (None, None) => {}
            }
            if let Some(c) = i_coord.and_then(|i| val_u64(row, i)) {
                metrics.extra.push((tr("Coordinators").into(), c.to_string()));
            }
        }
        metrics
    }

    fn build_session_action_sql(&self, action: SessionAction, id: &str) -> Option<String> {
        let safe_id = validate_trino_query_id(id)?;
        match action {
            SessionAction::CancelQuery | SessionAction::TerminateSession => {
                Some(format!("CALL system.runtime.kill_query('{safe_id}');"))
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
        Err(trf!("{operation} is not supported on this engine.", operation = op.label()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, QueryResult, Value};

    #[test]
    fn trino_and_presto_dashboard_queries_are_read_only_and_parse_cleanly() {
        assert!(TRINO_DASHBOARD.supports_sessions());
        assert!(!TRINO_DASHBOARD.supports_users_roles());
        assert!(TRINO_DASHBOARD.available_ops().is_empty());

        let sess_sql = TRINO_DASHBOARD.sessions_query().expect("sessions_query");
        assert!(sess_sql.contains("system.runtime.queries"), "{sess_sql}");
        let metrics_sql = TRINO_DASHBOARD.metrics_query().expect("metrics_query");
        assert!(metrics_sql.contains("system.runtime.nodes"), "{metrics_sql}");

        for engine in [EngineKind::Trino, EngineKind::Presto] {
            assert_eq!(
                QueryClassifier::classify(engine, sess_sql).kind,
                StatementKind::Read,
                "{engine:?} sessions_query must classify as Read"
            );
            assert_eq!(
                QueryClassifier::classify(engine, metrics_sql).kind,
                StatementKind::Read,
                "{engine:?} metrics_query must classify as Read"
            );
        }

        let named_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "query_id".into(), ..Default::default() },
                ColumnInfo { name: "user".into(), ..Default::default() },
                ColumnInfo { name: "source".into(), ..Default::default() },
                ColumnInfo { name: "state".into(), ..Default::default() },
                ColumnInfo { name: "duration_secs".into(), ..Default::default() },
                ColumnInfo { name: "query".into(), ..Default::default() },
                ColumnInfo { name: "is_self".into(), ..Default::default() },
            ],
            rows: vec![
                vec![
                    Value::Text("20261217_110000_00042_abcde".into()),
                    Value::Text("analyst".into()),
                    Value::Text("manta".into()),
                    Value::Text("RUNNING".into()),
                    Value::Float(12.5),
                    Value::Text("SELECT count(*) FROM hive.default.orders".into()),
                    Value::Bool(false),
                ],
                vec![
                    Value::Text("20261217_110001_00043_abcde".into()),
                    Value::Text("manta".into()),
                    Value::Text("manta".into()),
                    Value::Text("FINISHED".into()),
                    Value::Float(0.2),
                    Value::Text("SELECT * FROM system.runtime.queries".into()),
                    Value::Bool(true),
                ],
            ],
            ..Default::default()
        };
        let sessions = TRINO_DASHBOARD.parse_sessions(&named_res);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "20261217_110000_00042_abcde");
        assert_eq!(sessions[0].user, "analyst");
        assert_eq!(sessions[0].state, "RUNNING");
        assert_eq!(sessions[0].duration_secs, Some(12.5));
        assert!(sessions[0].is_active);
        assert!(!sessions[0].is_self);
        assert!(!sessions[1].is_active);
        assert!(sessions[1].is_self);

        let metrics_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "server_version".into(), ..Default::default() },
                ColumnInfo { name: "total_nodes".into(), ..Default::default() },
                ColumnInfo { name: "active_nodes".into(), ..Default::default() },
                ColumnInfo { name: "coordinator_nodes".into(), ..Default::default() },
            ],
            rows: vec![vec![
                Value::Text("467".into()),
                Value::Int(4),
                Value::Int(4),
                Value::Int(1),
            ]],
            ..Default::default()
        };
        let metrics = TRINO_DASHBOARD.parse_metrics(&sessions, Some(&metrics_res), None);
        assert_eq!(metrics.active_connections, 1);
        assert_eq!(metrics.total_connections, 2);
        assert_eq!(metrics.server_version.as_deref(), Some("467"));
        assert_eq!(
            metrics.extra,
            vec![
                ("Active nodes".into(), "4/4".into()),
                ("Coordinators".into(), "1".into()),
            ]
        );
    }

    #[test]
    fn trino_kill_query_strictly_validates_query_id() {
        let sql = TRINO_DASHBOARD
            .build_session_action_sql(SessionAction::CancelQuery, "20261217_110000_00042_abcde")
            .expect("valid Trino query_id");
        assert_eq!(
            sql,
            "CALL system.runtime.kill_query('20261217_110000_00042_abcde');"
        );
        for engine in [EngineKind::Trino, EngineKind::Presto] {
            assert_eq!(
                QueryClassifier::classify(engine, &sql).kind,
                StatementKind::Write,
                "{engine:?} kill_query must classify as Write"
            );
        }

        // Hyphenated synthetic query IDs are also accepted cleanly.
        assert_eq!(
            TRINO_DASHBOARD
                .build_session_action_sql(SessionAction::TerminateSession, "qid-123_abc")
                .as_deref(),
            Some("CALL system.runtime.kill_query('qid-123_abc');")
        );

        // Quotes, spaces, semicolons, backslashes, control chars, and non-ASCII are strictly rejected.
        for payload in [
            "",
            "   ",
            "abc' OR '1'='1",
            "abc'; DROP TABLE t; --",
            "abc\\'; DROP TABLE t;",
            "has space",
            "bad\nid",
            "bad\rid",
            "bad\0id",
            "bad.id",
            "bad/id",
            "ünicode",
        ] {
            assert_eq!(
                TRINO_DASHBOARD.build_session_action_sql(SessionAction::CancelQuery, payload),
                None,
                "unsafe query_id {payload:?} must be rejected"
            );
        }
    }
}
