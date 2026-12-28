//! Shared MySQL-wire OLAP Server Dashboard & Maintenance dialect for Apache Doris and
//! StarRocks (`SHOW FULL PROCESSLIST`, `KILL QUERY` / `KILL`, `ANALYZE TABLE`,
//! `information_schema.*_privileges` on Doris, and `sys.grants_to_users` on StarRocks 3.x).

use crate::i18n::tr;
use crate::trf;
use manta_core::connection::EngineKind;
use manta_core::driver::QueryResult;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind, Privilege,
    ServerMetrics, ServerRole, ServerSession, SessionAction, parse_roles_with_default_login,
    quote_sql_string, resolve_table_ref, val_bool, val_f64, val_non_empty_str, val_str,
};
use crate::grid::split_object_ref;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OlapMySqlFlavor {
    Doris,
    StarRocks,
}

pub struct OlapMySqlDashboard {
    engine: EngineKind,
    flavor: OlapMySqlFlavor,
}

pub(crate) static DORIS_DASHBOARD: OlapMySqlDashboard = OlapMySqlDashboard {
    engine: EngineKind::Doris,
    flavor: OlapMySqlFlavor::Doris,
};
pub(crate) static STARROCKS_DASHBOARD: OlapMySqlDashboard = OlapMySqlDashboard {
    engine: EngineKind::StarRocks,
    flavor: OlapMySqlFlavor::StarRocks,
};

const OLAP_OPS: &[MaintenanceOp] = &[MaintenanceOp::Analyze];

const DORIS_DB_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
    Privilege::Create,
];

const DORIS_TABLE_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
    Privilege::Create,
];

const STARROCKS_DB_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
    Privilege::Update,
    Privilege::Delete,
    Privilege::Create,
];

const STARROCKS_TABLE_PRIVILEGES: &[Privilege] = &[
    Privilege::All,
    Privilege::Select,
    Privilege::Insert,
    Privilege::Update,
    Privilege::Delete,
];

fn dedup_valid_privileges(privileges: &[Privilege], valid: &[Privilege]) -> Result<Vec<Privilege>, String> {
    let mut chosen = Vec::new();
    for &p in privileges {
        if valid.contains(&p) && !chosen.contains(&p) {
            chosen.push(p);
        }
    }
    if chosen.is_empty() {
        return Err(tr("Select at least one privilege.").into());
    }
    Ok(chosen)
}

fn format_grantee_literal(role: &ServerRole) -> String {
    let host = role.host.as_deref().unwrap_or("%");
    format!(
        "{}@{}",
        quote_sql_string(&role.name),
        quote_sql_string(host)
    )
}

fn resolve_table_target(
    engine: EngineKind,
    database: &str,
    table: Option<&str>,
) -> Result<String, String> {
    let tbl = table
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| tr("Select a target table.").to_string())?;
    let (schema, name) = split_object_ref(engine, tbl);
    let db = schema.or_else(|| (!database.trim().is_empty()).then_some(database.trim()));
    Ok(quote_qualified(engine, db, name))
}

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
        // Doris/StarRocks SHOW FULL PROCESSLIST defaults to CurrentConnected/Server first, then Id, User, Host, Db, Command, Time, State, Info.
        let named = !result.columns.is_empty();
        let i_self = if named {
            col_idx(result, &["CurrentConnected", "is_self"])
        } else {
            Some(0)
        };
        let i_id = if named {
            col_idx(result, &["Id", "id"])
        } else {
            Some(1)
        };
        let i_user = if named {
            col_idx(result, &["User", "user", "username"])
        } else {
            Some(2)
        };
        let i_addr = if named {
            col_idx(result, &["Host", "host", "client_addr"])
        } else {
            Some(3)
        };
        let i_db = if named {
            col_idx(result, &["Db", "db", "database_name"])
        } else {
            Some(4)
        };
        let i_cmd = if named {
            col_idx(result, &["Command", "command"])
        } else {
            Some(5)
        };
        let i_dur = if named {
            col_idx(result, &["Time", "time", "duration_secs"])
        } else {
            Some(6)
        };
        let i_state = if named {
            col_idx(result, &["State", "state"])
        } else {
            Some(7)
        };
        let i_query = if named {
            col_idx(result, &["Info", "info", "query"])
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
                metrics.extra.push((tr("Databases").into(), dbs));
            }
            if let Some(tables) = i_tables.and_then(|i| val_non_empty_str(row, i)) {
                metrics.extra.push((tr("Tables").into(), tables));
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
        let table_ref = resolve_table_ref(self.engine, scope);
        match op {
            MaintenanceOp::Analyze => table_ref
                .map(|t| format!("ANALYZE TABLE {t};"))
                .ok_or_else(|| tr("Select a table to run ANALYZE TABLE.").into()),
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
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
        match self.flavor {
            OlapMySqlFlavor::Doris => Some(
                "SELECT \
                    GRANTEE AS grantee, \
                    MAX(CASE WHEN PRIVILEGE_TYPE IN ('ADMIN_PRIV', 'GRANT_PRIV', 'SUPER') THEN 1 ELSE 0 END) AS is_superuser \
                 FROM information_schema.user_privileges \
                 GROUP BY GRANTEE \
                 ORDER BY GRANTEE ASC \
                 LIMIT 500",
            ),
            OlapMySqlFlavor::StarRocks => Some(
                "SELECT \
                    GRANTEE AS grantee, \
                    MAX(CASE WHEN PRIVILEGE_TYPE IN ('USER_ADMIN', 'GRANT_PRIV', 'ADMIN_PRIV', 'SUPER') \
                        OR (OBJECT_TYPE = 'SYSTEM' AND PRIVILEGE_TYPE IN ('ALL', 'GRANT', 'OPERATE')) \
                        THEN 1 ELSE 0 END) AS is_superuser \
                 FROM sys.grants_to_users \
                 GROUP BY GRANTEE \
                 ORDER BY GRANTEE ASC \
                 LIMIT 500",
            ),
        }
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
                    missing_on: 0,
                })
            })
            .collect()
    }

    fn role_grants_query(&self, role: &ServerRole) -> Option<String> {
        let g = quote_sql_string(&format_grantee_literal(role));
        match self.flavor {
            OlapMySqlFlavor::Doris => Some(format!(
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
            )),
            OlapMySqlFlavor::StarRocks => Some(format!(
                "SELECT CONCAT( \
                    PRIVILEGE_TYPE, \
                    ' ON ', \
                    COALESCE(NULLIF(OBJECT_TYPE, ''), 'OBJECT'), \
                    CASE \
                        WHEN COALESCE(OBJECT_DATABASE, '') <> '' AND COALESCE(OBJECT_NAME, '') <> '' \
                            THEN CONCAT(' ', OBJECT_DATABASE, '.', OBJECT_NAME) \
                        WHEN COALESCE(OBJECT_DATABASE, '') <> '' \
                            THEN CONCAT(' ', OBJECT_DATABASE) \
                        WHEN COALESCE(OBJECT_NAME, '') <> '' \
                            THEN CONCAT(' ', OBJECT_NAME) \
                        ELSE '' \
                    END \
                 ) AS grant_line \
                 FROM sys.grants_to_users \
                 WHERE GRANTEE = {g} \
                 ORDER BY grant_line ASC \
                 LIMIT 300"
            )),
        }
    }

    fn available_privileges(&self, scope: GrantScopeKind) -> &'static [Privilege] {
        match (self.flavor, scope) {
            (OlapMySqlFlavor::Doris, GrantScopeKind::Database) => DORIS_DB_PRIVILEGES,
            (OlapMySqlFlavor::Doris, GrantScopeKind::Table) => DORIS_TABLE_PRIVILEGES,
            (OlapMySqlFlavor::StarRocks, GrantScopeKind::Database) => STARROCKS_DB_PRIVILEGES,
            (OlapMySqlFlavor::StarRocks, GrantScopeKind::Table) => STARROCKS_TABLE_PRIVILEGES,
            (OlapMySqlFlavor::Doris | OlapMySqlFlavor::StarRocks, GrantScopeKind::Columns) => &[],
        }
    }

    fn build_grant_sql(
        &self,
        action: GrantAction,
        role: &ServerRole,
        scope: GrantScopeKind,
        database: &str,
        table: Option<&str>,
        _columns_csv: &str,
        privileges: &[Privilege],
    ) -> Result<String, String> {
        if scope == GrantScopeKind::Columns {
            return Err(tr("Column-level privileges are not supported on this engine.").into());
        }
        let valid = self.available_privileges(scope);
        let chosen = dedup_valid_privileges(privileges, valid)?;
        let principal = format_grantee_literal(role);
        let (verb, prep) = match action {
            GrantAction::Grant => ("GRANT", "TO"),
            GrantAction::Revoke => ("REVOKE", "FROM"),
        };

        match self.flavor {
            OlapMySqlFlavor::Doris => {
                let priv_list = if chosen.contains(&Privilege::All) {
                    "ALL".to_string()
                } else {
                    chosen
                        .iter()
                        .filter_map(|p| match p {
                            Privilege::All => Some("ALL"),
                            Privilege::Select => Some("SELECT_PRIV"),
                            Privilege::Insert => Some("LOAD_PRIV"),
                            Privilege::Create => Some("CREATE_PRIV"),
                            Privilege::Update
                            | Privilege::Delete
                            | Privilege::References
                            | Privilege::Connect
                            | Privilege::MongoRead
                            | Privilege::MongoReadWrite
                            | Privilege::MongoDbAdmin
                            | Privilege::MongoUserAdmin
                            | Privilege::MongoDbOwner
                            | Privilege::RedisRead
                            | Privilege::RedisWrite
                            | Privilege::RedisAdmin
                            | Privilege::RedisDangerous => None,
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                if priv_list.is_empty() {
                    return Err(tr("Select at least one valid Doris privilege.").into());
                }
                let target = match scope {
                    GrantScopeKind::Database => {
                        let db = database.trim();
                        if db.is_empty() {
                            return Err(tr("No active database selected.").into());
                        }
                        format!("{}.*", quote_ident(self.engine, db))
                    }
                    GrantScopeKind::Table => resolve_table_target(self.engine, database, table)?,
                    GrantScopeKind::Columns => unreachable!(),
                };
                Ok(format!("{verb} {priv_list} ON {target} {prep} {principal};"))
            }
            OlapMySqlFlavor::StarRocks => {
                let starrocks_privs = |list: &[Privilege]| -> String {
                    if list.contains(&Privilege::All) {
                        "ALL".to_string()
                    } else {
                        list.iter()
                            .filter_map(|p| match p {
                                Privilege::All => Some("ALL"),
                                Privilege::Select => Some("SELECT"),
                                Privilege::Insert => Some("INSERT"),
                                Privilege::Update => Some("UPDATE"),
                                Privilege::Delete => Some("DELETE"),
                                Privilege::Create => Some("CREATE TABLE"),
                                Privilege::References
                                | Privilege::Connect
                                | Privilege::MongoRead
                                | Privilege::MongoReadWrite
                                | Privilege::MongoDbAdmin
                                | Privilege::MongoUserAdmin
                                | Privilege::MongoDbOwner
                                | Privilege::RedisRead
                                | Privilege::RedisWrite
                                | Privilege::RedisAdmin
                                | Privilege::RedisDangerous => None,
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                };
                let target = match scope {
                    GrantScopeKind::Database => {
                        let db = database.trim();
                        if db.is_empty() {
                            return Err(tr("No active database selected.").into());
                        }
                        let db_q = quote_ident(self.engine, db);
                        if chosen.contains(&Privilege::Create) {
                            if chosen.len() > 1 {
                                return Err(
                                    tr("StarRocks grants CREATE TABLE on DATABASE separately from table privileges on ALL TABLES IN DATABASE. Select either CREATE or table privileges.").into(),
                                );
                            }
                            return Ok(format!(
                                "{verb} CREATE TABLE ON DATABASE {db_q} {prep} USER {principal};"
                            ));
                        }
                        format!("ALL TABLES IN DATABASE {db_q}")
                    }
                    GrantScopeKind::Table => {
                        let tbl = resolve_table_target(self.engine, database, table)?;
                        format!("TABLE {tbl}")
                    }
                    GrantScopeKind::Columns => unreachable!(),
                };
                let priv_list = starrocks_privs(&chosen);
                if priv_list.is_empty() {
                    return Err(tr("Select at least one valid StarRocks privilege.").into());
                }
                Ok(format!(
                    "{verb} {priv_list} ON {target} {prep} USER {principal};"
                ))
            }
        }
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
                missing_on: 0,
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

        let unnamed_proc = QueryResult {
            columns: Vec::new(),
            rows: vec![
                vec![
                    Value::Text(String::new()),
                    Value::Int(77),
                    Value::Text("etl".into()),
                    Value::Text("10.0.0.9:51000".into()),
                    Value::Text("dw".into()),
                    Value::Text("Query".into()),
                    Value::Int(3),
                    Value::Text("RUNNING".into()),
                    Value::Text("SELECT 1".into()),
                ],
                vec![
                    Value::Text("Yes".into()),
                    Value::Int(78),
                    Value::Text("root".into()),
                    Value::Text("127.0.0.1:51001".into()),
                    Value::Text("dw".into()),
                    Value::Text("Sleep".into()),
                    Value::Int(0),
                    Value::Text(String::new()),
                    Value::Text(String::new()),
                ],
            ],
            ..Default::default()
        };
        let unnamed_sessions = DORIS_DASHBOARD.parse_sessions(&unnamed_proc);
        assert_eq!(unnamed_sessions.len(), 2);
        assert_eq!(unnamed_sessions[0].id, "77");
        assert_eq!(unnamed_sessions[0].user, "etl");
        assert_eq!(unnamed_sessions[0].client_addr.as_deref(), Some("10.0.0.9:51000"));
        assert_eq!(unnamed_sessions[0].database, "dw");
        assert_eq!(unnamed_sessions[0].command, "Query");
        assert_eq!(unnamed_sessions[0].duration_secs, Some(3.0));
        assert_eq!(unnamed_sessions[0].state, "RUNNING");
        assert_eq!(unnamed_sessions[0].query, "SELECT 1");
        assert!(unnamed_sessions[0].is_active && !unnamed_sessions[0].is_self);
        assert!(unnamed_sessions[1].is_self && !unnamed_sessions[1].is_active);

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
            missing_on: 0,
        };
        // Doris: SELECT_PRIV, LOAD_PRIV, CREATE_PRIV, ALL, and `'user'@'host'` principals.
        assert!(
            DORIS_DASHBOARD
                .roles_query()
                .unwrap()
                .contains("information_schema.user_privileges")
        );
        assert_eq!(
            DORIS_DASHBOARD
                .build_grant_sql(
                    GrantAction::Grant,
                    &role,
                    GrantScopeKind::Database,
                    "analytics",
                    None,
                    "",
                    &[Privilege::Select, Privilege::Insert, Privilege::Select, Privilege::Create],
                )
                .unwrap(),
            "GRANT SELECT_PRIV, LOAD_PRIV, CREATE_PRIV ON `analytics`.* TO 'analyst'@'%';"
        );
        assert_eq!(
            DORIS_DASHBOARD
                .build_grant_sql(
                    GrantAction::Revoke,
                    &role,
                    GrantScopeKind::Table,
                    "analytics",
                    Some("orders"),
                    "",
                    &[Privilege::All, Privilege::Select],
                )
                .unwrap(),
            "REVOKE ALL ON `analytics`.`orders` FROM 'analyst'@'%';"
        );

        // StarRocks 3.x: queries sys.grants_to_users and emits ON TABLE / ON ALL TABLES IN DATABASE / ON DATABASE ... TO USER.
        let sr_roles_sql = STARROCKS_DASHBOARD.roles_query().unwrap();
        assert!(sr_roles_sql.contains("sys.grants_to_users"), "{sr_roles_sql}");
        let sr_grants_sql = STARROCKS_DASHBOARD.role_grants_query(&role).unwrap();
        assert!(sr_grants_sql.contains("sys.grants_to_users"), "{sr_grants_sql}");
        let sr_roles = parse_roles(
            EngineKind::StarRocks,
            &QueryResult {
                columns: vec![
                    ColumnInfo { name: "grantee".into(), ..Default::default() },
                    ColumnInfo { name: "is_superuser".into(), ..Default::default() },
                ],
                rows: vec![vec![Value::Text("'root'@'%'".into()), Value::Int(1)]],
                ..Default::default()
            },
        );
        assert_eq!(sr_roles.len(), 1);
        assert_eq!(sr_roles[0].name, "root");
        assert!(sr_roles[0].is_superuser);

        assert_eq!(
            STARROCKS_DASHBOARD
                .build_grant_sql(
                    GrantAction::Grant,
                    &role,
                    GrantScopeKind::Table,
                    "analytics",
                    Some("orders"),
                    "",
                    &[Privilege::Select, Privilege::Update, Privilege::Select],
                )
                .unwrap(),
            "GRANT SELECT, UPDATE ON TABLE `analytics`.`orders` TO USER 'analyst'@'%';"
        );
        assert_eq!(
            STARROCKS_DASHBOARD
                .build_grant_sql(
                    GrantAction::Revoke,
                    &role,
                    GrantScopeKind::Database,
                    "analytics",
                    None,
                    "",
                    &[Privilege::Select, Privilege::Delete],
                )
                .unwrap(),
            "REVOKE SELECT, DELETE ON ALL TABLES IN DATABASE `analytics` FROM USER 'analyst'@'%';"
        );
        assert_eq!(
            STARROCKS_DASHBOARD
                .build_grant_sql(
                    GrantAction::Grant,
                    &role,
                    GrantScopeKind::Database,
                    "analytics",
                    None,
                    "",
                    &[Privilege::All],
                )
                .unwrap(),
            "GRANT ALL ON ALL TABLES IN DATABASE `analytics` TO USER 'analyst'@'%';"
        );
        assert_eq!(
            STARROCKS_DASHBOARD
                .build_grant_sql(
                    GrantAction::Grant,
                    &role,
                    GrantScopeKind::Database,
                    "analytics",
                    None,
                    "",
                    &[Privilege::Create],
                )
                .unwrap(),
            "GRANT CREATE TABLE ON DATABASE `analytics` TO USER 'analyst'@'%';"
        );
        assert!(
            STARROCKS_DASHBOARD
                .build_grant_sql(
                    GrantAction::Grant,
                    &role,
                    GrantScopeKind::Database,
                    "analytics",
                    None,
                    "",
                    &[Privilege::Create, Privilege::Select],
                )
                .is_err()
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
