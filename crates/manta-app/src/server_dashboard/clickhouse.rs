//! ClickHouse Server Dashboard & Maintenance dialect (`system.processes`, `system.metrics`,
//! `system.users`/`system.roles`, and `OPTIMIZE TABLE ... FINAL`).

use crate::i18n::tr;
use crate::trf;
use manta_core::connection::EngineKind;
use manta_core::driver::QueryResult;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind, Privilege,
    ServerMetrics, ServerRole, ServerSession, SessionAction, build_grant_sql_with, format_bytes,
    parse_roles_with_default_login, resolve_table_ref, val_bool, val_f64, val_non_empty_str,
    val_str, val_u64,
};

pub struct ClickHouseDashboard;

pub(crate) static CLICKHOUSE_DASHBOARD: ClickHouseDashboard = ClickHouseDashboard;

const CLICKHOUSE_OPS: &[MaintenanceOp] = &[MaintenanceOp::OptimizeTable];

const CLICKHOUSE_DB_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
    Privilege::Create,
];

const CLICKHOUSE_TABLE_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
];

const CLICKHOUSE_COLUMN_PRIVILEGES: &[Privilege] = &[Privilege::Select, Privilege::Insert];

/// Formats a ClickHouse single-quoted string literal, escaping backslashes and single quotes,
/// and returns `None` if `s` contains control characters (such as NUL, CR, or LF).
fn escape_clickhouse_query_id(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len() + 2);
    out.push('\'');
    for ch in trimmed.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            other => out.push(other),
        }
    }
    out.push('\'');
    Some(out)
}

fn col_idx(result: &QueryResult, candidates: &[&str]) -> Option<usize> {
    candidates.iter().find_map(|name| {
        result
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    })
}

impl DashboardDialect for ClickHouseDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        true
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                query_id AS id, \
                user AS username, \
                current_database AS database_name, \
                if(is_cancelled = 1, 'Cancelling', 'Running') AS state, \
                if(is_initial_query = 1, 'Initial', 'Subquery') AS command, \
                toFloat64(elapsed) AS duration_secs, \
                toString(address) AS client_addr, \
                query, \
                (query LIKE '%FROM system.processes%') AS is_self \
             FROM system.processes \
             ORDER BY elapsed DESC \
             LIMIT 200",
        )
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some(
            "SELECT \
                version() AS server_version, \
                toUInt64(uptime()) AS uptime_secs",
        )
    }

    fn optional_status_query(&self) -> Option<&'static str> {
        Some(
            "SELECT metric, toInt64(value) AS value \
             FROM system.metrics \
             WHERE metric IN ('Query', 'TCPConnection', 'HTTPConnection', 'MemoryTracking') \
             UNION ALL \
             SELECT metric, toInt64(value) AS value \
             FROM system.asynchronous_metrics \
             WHERE metric IN ('MaxPartCountForPartition', 'NumberOfDatabases', 'NumberOfTables') \
             LIMIT 16",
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
            col_idx(result, &["database_name", "current_database", "database"])
        } else {
            Some(2)
        };
        let i_state = if named {
            col_idx(result, &["state"])
        } else {
            Some(3)
        };
        let i_cmd = if named {
            col_idx(result, &["command"])
        } else {
            Some(4)
        };
        let i_init = if named {
            col_idx(result, &["is_initial_query"])
        } else {
            None
        };
        let i_dur = if named {
            col_idx(result, &["duration_secs", "elapsed"])
        } else {
            Some(5)
        };
        let i_addr = if named {
            col_idx(result, &["client_addr", "address"])
        } else {
            Some(6)
        };
        let i_query = if named {
            col_idx(result, &["query"])
        } else {
            Some(7)
        };
        let i_self = if named {
            col_idx(result, &["is_self"])
        } else {
            Some(8)
        };

        result
            .rows
            .iter()
            .filter_map(|row| {
                let id = i_id.and_then(|i| val_non_empty_str(row, i))?;
                let state = i_state
                    .and_then(|i| val_non_empty_str(row, i))
                    .unwrap_or_else(|| "Running".to_string());
                let command = i_cmd
                    .and_then(|i| val_non_empty_str(row, i))
                    .or_else(|| {
                        i_init.map(|i| {
                            if val_bool(row, i) {
                                "Initial".to_string()
                            } else {
                                "Subquery".to_string()
                            }
                        })
                    })
                    .unwrap_or_else(|| "Query".to_string());
                let is_active = !state.eq_ignore_ascii_case("idle");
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
            let i_up = if named {
                col_idx(prim, &["uptime_secs", "uptime"])
            } else {
                Some(1)
            };
            metrics.server_version = i_ver.and_then(|i| val_non_empty_str(row, i));
            metrics.uptime_secs = i_up.and_then(|i| val_u64(row, i));
        }

        if let Some(st) = status {
            for row in &st.rows {
                let metric_name = val_str(row, 0);
                let val_text = val_str(row, 1);
                match metric_name.as_str() {
                    "Query" => metrics.extra.push((tr("Active queries").into(), val_text)),
                    "TCPConnection" => metrics.extra.push((tr("TCP conns").into(), val_text)),
                    "HTTPConnection" => metrics.extra.push((tr("HTTP conns").into(), val_text)),
                    "MemoryTracking" => {
                        if let Some(bytes) = val_u64(row, 1) {
                            metrics.extra.push((tr("Memory").into(), format_bytes(bytes)));
                        }
                    }
                    "MaxPartCountForPartition" => {
                        metrics.extra.push((tr("Max parts/part").into(), val_text));
                    }
                    "NumberOfDatabases" => metrics.extra.push((tr("Databases").into(), val_text)),
                    "NumberOfTables" => metrics.extra.push((tr("Tables").into(), val_text)),
                    _ => {}
                }
            }
        }
        metrics
    }

    fn build_session_action_sql(&self, action: SessionAction, id: &str) -> Option<String> {
        let escaped_id = escape_clickhouse_query_id(id)?;
        match action {
            SessionAction::CancelQuery | SessionAction::TerminateSession => {
                Some(format!("KILL QUERY WHERE query_id = {escaped_id};"))
            }
        }
    }

    fn available_ops(&self) -> &'static [MaintenanceOp] {
        CLICKHOUSE_OPS
    }

    fn maintenance_scope_kind(&self, op: MaintenanceOp) -> OpScopeKind {
        match op {
            MaintenanceOp::OptimizeTable => OpScopeKind::TableOnly,
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Analyze
            | MaintenanceOp::Reindex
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
        let table_ref = resolve_table_ref(EngineKind::ClickHouse, scope);
        match op {
            MaintenanceOp::OptimizeTable => table_ref
                .map(|t| format!("OPTIMIZE TABLE {t} FINAL;"))
                .ok_or_else(|| tr("Select a table to run OPTIMIZE TABLE.").into()),
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Analyze
            | MaintenanceOp::Reindex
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
            "SELECT name, can_login, is_superuser, can_create_db, can_create_role \
             FROM ( \
                 SELECT name, 1 AS can_login, 0 AS is_superuser, 0 AS can_create_db, 0 AS can_create_role \
                 FROM system.users \
                 UNION ALL \
                 SELECT name, 0 AS can_login, 0 AS is_superuser, 0 AS can_create_db, 0 AS can_create_role \
                 FROM system.roles \
             ) \
             ORDER BY can_login DESC, name ASC \
             LIMIT 500",
        )
    }

    fn parse_roles(&self, result: &QueryResult) -> Vec<ServerRole> {
        parse_roles_with_default_login(result, true)
    }

    fn role_grants_query(&self, role: &ServerRole) -> Option<String> {
        Some(format!(
            "SHOW GRANTS FOR {};",
            quote_ident(EngineKind::ClickHouse, &role.name)
        ))
    }

    fn available_privileges(&self, scope: GrantScopeKind) -> &'static [Privilege] {
        match scope {
            GrantScopeKind::Database => CLICKHOUSE_DB_PRIVILEGES,
            GrantScopeKind::Table => CLICKHOUSE_TABLE_PRIVILEGES,
            GrantScopeKind::Columns => CLICKHOUSE_COLUMN_PRIVILEGES,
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
            EngineKind::ClickHouse,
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
                        quote_ident(EngineKind::ClickHouse, database.trim())
                    ))
                }
                GrantScopeKind::Table | GrantScopeKind::Columns => {
                    let tbl = table
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .ok_or_else(|| tr("Select a target table.").to_string())?;
                    if let Some((db_part, tbl_part)) = tbl.split_once('.') {
                        Ok(quote_qualified(
                            EngineKind::ClickHouse,
                            Some(db_part.trim()),
                            tbl_part.trim(),
                        ))
                    } else {
                        let db = (!database.trim().is_empty()).then_some(database.trim());
                        Ok(quote_qualified(EngineKind::ClickHouse, db, tbl))
                    }
                }
            },
            || quote_ident(EngineKind::ClickHouse, &role.name),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_dashboard::{
        GrantAction, GrantScopeKind, Privilege, ServerRole, SessionAction,
    };
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, QueryResult, Value};

    #[test]
    fn clickhouse_dashboard_parses_processes_and_escapes_query_id_safely() {
        assert!(CLICKHOUSE_DASHBOARD.supports_sessions());
        let sess_sql = CLICKHOUSE_DASHBOARD
            .sessions_query()
            .expect("ClickHouse sessions_query should be Some");
        assert!(sess_sql.contains("system.processes"), "{sess_sql}");
        assert_eq!(
            QueryClassifier::classify(EngineKind::ClickHouse, sess_sql).kind,
            StatementKind::Read
        );

        let res = QueryResult {
            columns: vec![
                ColumnInfo { name: "query_id".into(), ..Default::default() },
                ColumnInfo { name: "user".into(), ..Default::default() },
                ColumnInfo { name: "current_database".into(), ..Default::default() },
                ColumnInfo { name: "elapsed".into(), ..Default::default() },
                ColumnInfo { name: "address".into(), ..Default::default() },
                ColumnInfo { name: "query".into(), ..Default::default() },
                ColumnInfo { name: "is_initial_query".into(), ..Default::default() },
            ],
            rows: vec![vec![
                Value::Text("qid-42".into()),
                Value::Text("analyst".into()),
                Value::Text("analytics".into()),
                Value::Float(4.25),
                Value::Text("10.0.0.8".into()),
                Value::Text("SELECT count() FROM events".into()),
                Value::Int(1),
            ]],
            ..Default::default()
        };

        let sessions = CLICKHOUSE_DASHBOARD.parse_sessions(&res);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "qid-42");
        assert_eq!(sessions[0].user, "analyst");
        assert_eq!(sessions[0].database, "analytics");
        assert_eq!(sessions[0].duration_secs, Some(4.25));
        assert_eq!(sessions[0].client_addr.as_deref(), Some("10.0.0.8"));
        assert_eq!(sessions[0].query, "SELECT count() FROM events");
        assert!(sessions[0].is_active);

        let cancel_sql = CLICKHOUSE_DASHBOARD
            .build_session_action_sql(SessionAction::CancelQuery, "qid-42")
            .expect("valid query_id builds KILL QUERY");
        assert_eq!(cancel_sql, "KILL QUERY WHERE query_id = 'qid-42';");
        assert_eq!(
            crate::server_dashboard::build_session_action_sql(
                EngineKind::ClickHouse,
                SessionAction::TerminateSession,
                "qid-42"
            )
            .as_deref(),
            Some("KILL QUERY WHERE query_id = 'qid-42';")
        );

        // Positional rows matching `sessions_query` output (without column headers).
        let positional = QueryResult {
            rows: vec![vec![
                Value::Text("qid-pos".into()),
                Value::Text("default".into()),
                Value::Text("logs".into()),
                Value::Text("Running".into()),
                Value::Text("Initial".into()),
                Value::Float(1.5),
                Value::Text("127.0.0.1".into()),
                Value::Text("SELECT * FROM system.processes".into()),
                Value::Int(1),
            ]],
            ..Default::default()
        };
        let pos_sessions = CLICKHOUSE_DASHBOARD.parse_sessions(&positional);
        assert_eq!(pos_sessions.len(), 1);
        assert_eq!(pos_sessions[0].id, "qid-pos");
        assert!(pos_sessions[0].is_self);
        assert!(pos_sessions[0].is_active);

        // SQL injection attempts via single-quote / backslash / control chars must be safely escaped or rejected.
        for payload in [
            "abc' OR '1'='1",
            "abc'; DROP TABLE system.users; --",
            "abc\\'; DROP TABLE system.users; --",
            "trailing_backslash\\",
        ] {
            if let Some(sql) =
                CLICKHOUSE_DASHBOARD.build_session_action_sql(SessionAction::CancelQuery, payload)
            {
                let literal = sql
                    .strip_prefix("KILL QUERY WHERE query_id = ")
                    .and_then(|s| s.strip_suffix(';'))
                    .unwrap_or_else(|| panic!("unexpected KILL QUERY shape: {sql}"));
                let inner = literal
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
                    .unwrap_or_else(|| panic!("expected single-quoted literal: {sql}"));

                // Every backslash and single quote inside the ClickHouse literal must be escaped
                // so the literal can never terminate early and inject SQL clauses.
                let mut chars = inner.chars();
                while let Some(ch) = chars.next() {
                    match ch {
                        '\\' => {
                            let next = chars.next().unwrap_or_else(|| {
                                panic!("trailing unescaped backslash in {sql}")
                            });
                            assert!(
                                matches!(next, '\\' | '\''),
                                "unexpected escape \\{next} in {sql}"
                            );
                        }
                        '\'' => panic!("unescaped single quote inside literal: {sql}"),
                        c if c.is_control() => {
                            panic!("control char escaped into SQL literal: {sql}")
                        }
                        _ => {}
                    }
                }

                // Also verify the escaped literal parses as a single literal expression inside
                // ClickHouseDialect (which parses WHERE query_id = '...').
                let probe = format!("SELECT 1 WHERE query_id = {literal}");
                let cls = QueryClassifier::classify(EngineKind::ClickHouse, &probe);
                assert_eq!(
                    cls.kind,
                    StatementKind::Read,
                    "escaped literal failed ClickHouse SQL parse: {probe} ({cls:?})"
                );
                assert_eq!(cls.statement_count, 1, "{probe}");
            }
        }

        for bad in ["", "   ", "bad\0id", "bad\nid", "bad\rid"] {
            assert_eq!(
                CLICKHOUSE_DASHBOARD.build_session_action_sql(SessionAction::CancelQuery, bad),
                None,
                "control/empty query_id {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn clickhouse_dashboard_metrics_users_grants_and_optimize_maintenance() {
        assert!(CLICKHOUSE_DASHBOARD.supports_users_roles());

        let metrics_sql = CLICKHOUSE_DASHBOARD
            .metrics_query()
            .expect("ClickHouse metrics_query");
        assert_eq!(
            QueryClassifier::classify(EngineKind::ClickHouse, metrics_sql).kind,
            StatementKind::Read
        );

        let status_sql = CLICKHOUSE_DASHBOARD
            .optional_status_query()
            .expect("ClickHouse optional_status_query");
        assert!(status_sql.contains("system.metrics"), "{status_sql}");
        assert_eq!(
            QueryClassifier::classify(EngineKind::ClickHouse, status_sql).kind,
            StatementKind::Read
        );

        let metrics_res = QueryResult {
            rows: vec![vec![Value::Text("24.8.1".into()), Value::Int(7200)]],
            ..Default::default()
        };
        let status_res = QueryResult {
            rows: vec![
                vec![Value::Text("Query".into()), Value::Int(3)],
                vec![Value::Text("TCPConnection".into()), Value::Int(12)],
                vec![Value::Text("MemoryTracking".into()), Value::Int(1024 * 1024)],
            ],
            ..Default::default()
        };
        let parsed_metrics =
            CLICKHOUSE_DASHBOARD.parse_metrics(&[], Some(&metrics_res), Some(&status_res));
        assert_eq!(parsed_metrics.server_version.as_deref(), Some("24.8.1"));
        assert_eq!(parsed_metrics.uptime_secs, Some(7200));
        assert_eq!(
            parsed_metrics.extra,
            vec![
                ("Active queries".into(), "3".into()),
                ("TCP conns".into(), "12".into()),
                ("Memory".into(), "1.0 MiB".into()),
            ]
        );

        let roles_sql = CLICKHOUSE_DASHBOARD
            .roles_query()
            .expect("ClickHouse roles_query");
        assert!(roles_sql.contains("system.users"), "{roles_sql}");
        assert_eq!(
            QueryClassifier::classify(EngineKind::ClickHouse, roles_sql).kind,
            StatementKind::Read
        );

        let role = ServerRole {
            name: "analyst".into(),
            host: None,
            can_login: true,
            is_superuser: false,
            can_create_db: false,
            can_create_role: false,
            connection_limit: None,
            missing_on: 0,
        };
        let grants_sql = CLICKHOUSE_DASHBOARD
            .role_grants_query(&role)
            .expect("ClickHouse role_grants_query");
        assert!(grants_sql.contains("SHOW GRANTS FOR"), "{grants_sql}");

        let grant = CLICKHOUSE_DASHBOARD
            .build_grant_sql(
                GrantAction::Grant,
                &role,
                GrantScopeKind::Table,
                "analytics",
                Some("events"),
                "",
                &[Privilege::Select],
            )
            .unwrap();
        assert_eq!(grant, "GRANT SELECT ON `analytics`.`events` TO `analyst`;");

        let db_revoke = CLICKHOUSE_DASHBOARD
            .build_grant_sql(
                GrantAction::Revoke,
                &role,
                GrantScopeKind::Database,
                "analytics",
                None,
                "",
                &[Privilege::All],
            )
            .unwrap();
        assert_eq!(db_revoke, "REVOKE ALL PRIVILEGES ON `analytics`.* FROM `analyst`;");

        let col_grant = CLICKHOUSE_DASHBOARD
            .build_grant_sql(
                GrantAction::Grant,
                &role,
                GrantScopeKind::Columns,
                "analytics",
                Some("events"),
                "id, ts",
                &[Privilege::Select],
            )
            .unwrap();
        assert_eq!(
            col_grant,
            "GRANT SELECT (`id`, `ts`) ON `analytics`.`events` TO `analyst`;"
        );

        let roles_res = QueryResult {
            columns: vec![
                ColumnInfo { name: "name".into(), ..Default::default() },
                ColumnInfo { name: "can_login".into(), ..Default::default() },
            ],
            rows: vec![
                vec![Value::Text("analyst".into()), Value::Int(1)],
                vec![Value::Text("reader_role".into()), Value::Int(0)],
            ],
            ..Default::default()
        };
        let parsed_roles = CLICKHOUSE_DASHBOARD.parse_roles(&roles_res);
        assert_eq!(parsed_roles.len(), 2);
        assert!(parsed_roles[0].can_login);
        assert!(!parsed_roles[1].can_login);

        assert_eq!(
            CLICKHOUSE_DASHBOARD.available_ops(),
            &[MaintenanceOp::OptimizeTable]
        );
        assert_eq!(
            CLICKHOUSE_DASHBOARD.maintenance_scope_kind(MaintenanceOp::OptimizeTable),
            OpScopeKind::TableOnly
        );
        assert_eq!(
            CLICKHOUSE_DASHBOARD
                .build_maintenance_sql(
                    MaintenanceOp::OptimizeTable,
                    &MaintenanceScope::Table("events".into()),
                    "analytics",
                )
                .unwrap(),
            "OPTIMIZE TABLE `events` FINAL;"
        );
        assert!(
            CLICKHOUSE_DASHBOARD
                .build_maintenance_sql(
                    MaintenanceOp::OptimizeTable,
                    &MaintenanceScope::Database,
                    "analytics",
                )
                .is_err()
        );
    }
}
