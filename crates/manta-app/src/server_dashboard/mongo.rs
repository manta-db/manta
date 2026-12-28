//! MongoDB Server Dashboard dialect (`currentOp`, `serverStatus`, `dbStats`,
//! collection maintenance commands, and `usersInfo` / role grant & revoke).

use crate::i18n::tr;
use crate::trf;
use std::borrow::Cow;
use std::collections::HashSet;

use manta_core::driver::{QueryResult, Value};
use serde_json::Value as JsonValue;

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind, Privilege,
    ServerMetrics, ServerRole, ServerSession, SessionAction, format_bytes,
};

pub struct MongoDashboard;

pub(crate) static MONGO_DASHBOARD: MongoDashboard = MongoDashboard;

const MONGO_OPS: &[MaintenanceOp] = &[
    MaintenanceOp::MongoValidate,
    MaintenanceOp::MongoCollStats,
    MaintenanceOp::MongoCompact,
];

const MONGO_DB_PRIVILEGES: &[Privilege] = &[
    Privilege::MongoRead,
    Privilege::MongoReadWrite,
    Privilege::MongoDbAdmin,
    Privilege::MongoUserAdmin,
    Privilege::MongoDbOwner,
];

/// Extracts the JSON command response document from a MongoDB `execute_read` [`QueryResult`].
///
/// `MongoDbDriver::execute_read` returns 2 columns (`_id`, `document`) where the `document`
/// cell is `Value::Json(<response_doc>)`.
fn extract_command_doc(result: &QueryResult) -> Option<Cow<'_, JsonValue>> {
    let row = result.rows.first()?;
    if let Some(doc_idx) = result
        .columns
        .iter()
        .position(|c| c.name.eq_ignore_ascii_case("document"))
        && let Some(cell) = row.get(doc_idx)
        && let Some(doc) = cell_as_json(cell)
    {
        return Some(doc);
    }
    row.iter().find_map(cell_as_json)
}

fn cell_as_json(cell: &Value) -> Option<Cow<'_, JsonValue>> {
    match cell {
        Value::Json(v) => Some(Cow::Borrowed(v)),
        Value::Text(s) => serde_json::from_str::<JsonValue>(s).ok().map(Cow::Owned),
        _ => None,
    }
}

fn json_f64(v: &JsonValue) -> Option<f64> {
    match v {
        JsonValue::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        JsonValue::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        JsonValue::Object(map) => {
            for key in ["$numberDouble", "$numberLong", "$numberInt", "$numberDecimal"] {
                if let Some(inner) = map.get(key).and_then(JsonValue::as_str)
                    && let Ok(f) = inner.trim().parse::<f64>()
                    && f.is_finite()
                {
                    return Some(f);
                }
            }
            None
        }
        _ => None,
    }
}

fn json_u64(v: &JsonValue) -> Option<u64> {
    match v {
        JsonValue::Number(n) => n
            .as_u64()
            .or_else(|| n.as_i64().and_then(|i| u64::try_from(i).ok()))
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite() && *f >= 0.0)
                    .map(|f| f as u64)
            }),
        JsonValue::String(s) => s
            .trim()
            .parse::<u64>()
            .ok()
            .or_else(|| {
                s.trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite() && *f >= 0.0)
                    .map(|f| f as u64)
            }),
        JsonValue::Object(map) => {
            for key in ["$numberLong", "$numberInt", "$numberDouble", "$numberDecimal"] {
                if let Some(inner) = map.get(key)
                    && let Some(u) = json_u64(inner)
                {
                    return Some(u);
                }
            }
            None
        }
        _ => None,
    }
}

fn json_id_string(v: &JsonValue) -> Option<String> {
    match v {
        JsonValue::Number(n) => Some(n.to_string()),
        JsonValue::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        JsonValue::Object(map) => {
            for key in ["$numberLong", "$numberInt"] {
                if let Some(s) = map.get(key).and_then(JsonValue::as_str) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn format_collection_cmd(cmd_key: &str, scope: &MaintenanceScope, op_label: &str) -> Result<String, String> {
    let coll = match scope {
        MaintenanceScope::Table(t) => t.trim(),
        MaintenanceScope::Database => "",
    };
    if coll.is_empty() {
        return Err(trf!("Select a collection to run {operation}.", operation = op_label));
    }
    let coll_json = serde_json::to_string(coll).map_err(|e| e.to_string())?;
    Ok(format!(r#"db.runCommand({{"{cmd_key}": {coll_json}}})"#))
}

impl DashboardDialect for MongoDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        true
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some(r#"db.adminCommand({"currentOp": true, "allUsers": false})"#)
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some(r#"db.adminCommand({"serverStatus": 1})"#)
    }

    fn optional_status_query(&self) -> Option<&'static str> {
        Some(r#"db.runCommand({"dbStats": 1})"#)
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        let Some(doc) = extract_command_doc(result) else {
            return Vec::new();
        };
        let Some(inprog) = doc.get("inprog").and_then(JsonValue::as_array) else {
            return Vec::new();
        };

        inprog
            .iter()
            .filter_map(|entry| {
                let id = entry.get("opid").and_then(json_id_string)?;
                let user = entry
                    .get("effectiveUsers")
                    .and_then(JsonValue::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|u| u.get("user"))
                    .and_then(JsonValue::as_str)
                    .or_else(|| entry.get("user").and_then(JsonValue::as_str))
                    .unwrap_or("")
                    .to_string();

                let ns = entry.get("ns").and_then(JsonValue::as_str).unwrap_or("");
                let database = ns.split('.').next().unwrap_or("").to_string();
                let op = entry.get("op").and_then(JsonValue::as_str).unwrap_or("");
                let active = entry
                    .get("active")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                let waiting_for_lock = entry
                    .get("waitingForLock")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);

                let state = if waiting_for_lock {
                    "waitingForLock".to_string()
                } else if active {
                    "active".to_string()
                } else {
                    "idle".to_string()
                };

                let duration_secs = entry
                    .get("secs_running")
                    .and_then(json_f64)
                    .or_else(|| {
                        entry
                            .get("microsecs_running")
                            .and_then(json_f64)
                            .map(|us| us / 1_000_000.0)
                    })
                    .map(|d| d.max(0.0));

                let wait_event = waiting_for_lock.then(|| "waitingForLock".to_string());
                let client_addr = entry
                    .get("client")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                let cmd_obj = entry.get("command").and_then(JsonValue::as_object);
                let is_self = cmd_obj.is_some_and(|m| {
                    m.contains_key("currentOp") || m.contains_key("$currentOp")
                });

                let query = match cmd_obj {
                    Some(m) if !m.is_empty() => serde_json::to_string(m).unwrap_or_default(),
                    _ if !ns.is_empty() => format!("{op} {ns}").trim().to_string(),
                    _ => String::new(),
                };

                Some(ServerSession {
                    id,
                    user,
                    database,
                    state,
                    command: op.to_string(),
                    duration_secs,
                    wait_event,
                    client_addr,
                    query,
                    is_self,
                    is_active: active,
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

        if let Some(doc) = primary.and_then(extract_command_doc) {
            metrics.server_version = doc
                .get("version")
                .and_then(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            metrics.uptime_secs = doc.get("uptime").and_then(json_u64);

            if let Some(conns) = doc.get("connections").and_then(JsonValue::as_object) {
                if let Some(current) = conns.get("current").and_then(json_u64) {
                    metrics.total_connections = current;
                    if let Some(available) = conns.get("available").and_then(json_u64) {
                        metrics.max_connections = Some(current.saturating_add(available));
                    }
                }
                if let Some(active) = conns.get("active").and_then(json_u64) {
                    metrics.active_connections = active;
                }
            }

            if let Some(resident_mb) = doc
                .get("mem")
                .and_then(|m| m.get("resident"))
                .and_then(json_u64)
            {
                metrics.extra.push((
                    tr("Resident RAM").into(),
                    format_bytes(resident_mb.saturating_mul(1024 * 1024)),
                ));
            }

            if let Some(cache) = doc
                .get("wiredTiger")
                .and_then(|wt| wt.get("cache"))
                .and_then(JsonValue::as_object)
                && let (Some(used), Some(max)) = (
                    cache.get("bytes currently in the cache").and_then(json_u64),
                    cache.get("maximum bytes configured").and_then(json_u64),
                )
            {
                metrics.extra.push((
                    tr("WT Cache").into(),
                    format!("{} / {}", format_bytes(used), format_bytes(max)),
                ));
            }

            if let Some(ops) = doc.get("opcounters").and_then(JsonValue::as_object) {
                let q = ops.get("query").and_then(json_u64).unwrap_or(0);
                let i = ops.get("insert").and_then(json_u64).unwrap_or(0);
                let u = ops.get("update").and_then(json_u64).unwrap_or(0);
                let d = ops.get("delete").and_then(json_u64).unwrap_or(0);
                metrics.extra.push((
                    tr("Op Counters").into(),
                    format!("Q:{q} I:{i} U:{u} D:{d}"),
                ));
            }
        }

        if let Some(doc) = status.and_then(extract_command_doc) {
            if let Some(data_bytes) = doc.get("dataSize").and_then(json_u64) {
                metrics
                    .extra
                    .push((tr("DB Data Size").into(), format_bytes(data_bytes)));
            }
            if let Some(storage_bytes) = doc.get("storageSize").and_then(json_u64) {
                metrics
                    .extra
                    .push((tr("Storage Size").into(), format_bytes(storage_bytes)));
            }
            if let Some(index_bytes) = doc.get("indexSize").and_then(json_u64) {
                metrics
                    .extra
                    .push((tr("Index Size").into(), format_bytes(index_bytes)));
            }
            if let Some(colls) = doc.get("collections").and_then(json_u64) {
                metrics
                    .extra
                    .push((tr("Collections").into(), colls.to_string()));
            }
        }

        metrics
    }

    fn build_session_action_sql(&self, _action: SessionAction, id: &str) -> Option<String> {
        let opid = id.trim().parse::<i64>().ok().filter(|&n| n > 0)?;
        Some(format!(r#"db.adminCommand({{"killOp": 1, "op": {opid}}})"#))
    }

    fn available_ops(&self) -> &'static [MaintenanceOp] {
        MONGO_OPS
    }

    fn maintenance_scope_kind(&self, op: MaintenanceOp) -> OpScopeKind {
        match op {
            MaintenanceOp::MongoValidate
            | MaintenanceOp::MongoCollStats
            | MaintenanceOp::MongoCompact
            | MaintenanceOp::RedisSlowLog
            | MaintenanceOp::RedisMemoryDoctor
            | MaintenanceOp::RedisSlowLogReset
            | MaintenanceOp::RedisBgSave
            | MaintenanceOp::RedisRewriteAof => OpScopeKind::TableOnly,
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Analyze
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
        match op {
            MaintenanceOp::MongoValidate => format_collection_cmd("validate", scope, op.label()),
            MaintenanceOp::MongoCollStats => format_collection_cmd("collStats", scope, op.label()),
            MaintenanceOp::MongoCompact => format_collection_cmd("compact", scope, op.label()),
            MaintenanceOp::Vacuum
            | MaintenanceOp::VacuumAnalyze
            | MaintenanceOp::Analyze
            | MaintenanceOp::Reindex
            | MaintenanceOp::OptimizeTable
            | MaintenanceOp::CheckTable
            | MaintenanceOp::IntegrityCheck
            | MaintenanceOp::Checkpoint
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
        Some(r#"db.adminCommand({"usersInfo": {"forAllDBs": true}})"#)
    }

    fn fallback_roles_query(&self) -> Option<&'static str> {
        Some(r#"db.runCommand({"usersInfo": 1})"#)
    }

    fn parse_roles(&self, result: &QueryResult) -> Vec<ServerRole> {
        let Some(doc) = extract_command_doc(result) else {
            return Vec::new();
        };
        let Some(users) = doc.get("users").and_then(JsonValue::as_array) else {
            return Vec::new();
        };

        let mut roles: Vec<ServerRole> = users
            .iter()
            .filter_map(|u| {
                let name = u.get("user").and_then(JsonValue::as_str)?.trim().to_string();
                if name.is_empty() {
                    return None;
                }
                let host = u
                    .get("db")
                    .and_then(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                let role_entries = u
                    .get("roles")
                    .and_then(JsonValue::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);

                let mut is_superuser = false;
                let mut can_create_db = false;
                let mut can_create_role = false;

                for r in role_entries {
                    let r_name = r.get("role").and_then(JsonValue::as_str).unwrap_or("");
                    let r_db = r.get("db").and_then(JsonValue::as_str).unwrap_or("");
                    if r_name == "root" || (r_name == "dbOwner" && r_db == "admin") {
                        is_superuser = true;
                    }
                    if matches!(
                        r_name,
                        "root"
                            | "dbAdminAnyDatabase"
                            | "readWriteAnyDatabase"
                            | "dbOwner"
                            | "dbAdmin"
                    ) {
                        can_create_db = true;
                    }
                    if matches!(
                        r_name,
                        "root" | "userAdminAnyDatabase" | "userAdmin" | "dbOwner"
                    ) {
                        can_create_role = true;
                    }
                }

                Some(ServerRole {
                    name,
                    host,
                    can_login: true,
                    is_superuser,
                    can_create_db,
                    can_create_role,
                    connection_limit: None,
                    missing_on: 0,
                })
            })
            .collect();

        roles.sort_by(|a, b| {
            b.is_superuser
                .cmp(&a.is_superuser)
                .then_with(|| a.host.cmp(&b.host))
                .then_with(|| a.name.cmp(&b.name))
        });
        roles
    }

    fn role_grants_query_for_db(&self, role: &ServerRole, database: &str) -> Option<String> {
        let user_json = serde_json::to_string(&role.name).ok()?;
        let user_db = role.host.as_deref().unwrap_or("").trim();
        let active_db = database.trim();

        if user_db == "admin" {
            Some(format!(
                r#"db.adminCommand({{"usersInfo": {user_json}, "showPrivileges": true}})"#
            ))
        } else if user_db.is_empty() || (!active_db.is_empty() && user_db == active_db) {
            Some(format!(
                r#"db.runCommand({{"usersInfo": {user_json}, "showPrivileges": true}})"#
            ))
        } else {
            let db_json = serde_json::to_string(user_db).ok()?;
            Some(format!(
                r#"db.adminCommand({{"usersInfo": {{"user": {user_json}, "db": {db_json}}}, "showPrivileges": true}})"#
            ))
        }
    }

    fn parse_role_grants(&self, result: &QueryResult) -> Vec<String> {
        let Some(doc) = extract_command_doc(result) else {
            return Vec::new();
        };
        let Some(users) = doc.get("users").and_then(JsonValue::as_array) else {
            return Vec::new();
        };

        let mut lines = Vec::new();
        let mut direct_seen: HashSet<(String, String)> = HashSet::new();

        for u in users {
            if let Some(roles) = u.get("roles").and_then(JsonValue::as_array) {
                for r in roles {
                    if let (Some(role_name), Some(db)) = (
                        r.get("role").and_then(JsonValue::as_str),
                        r.get("db").and_then(JsonValue::as_str),
                    ) {
                        direct_seen.insert((role_name.to_string(), db.to_string()));
                        lines.push(format!("{role_name} ON {db}"));
                    }
                }
            }
            if let Some(inherited) = u.get("inheritedRoles").and_then(JsonValue::as_array) {
                for r in inherited {
                    if let (Some(role_name), Some(db)) = (
                        r.get("role").and_then(JsonValue::as_str),
                        r.get("db").and_then(JsonValue::as_str),
                    ) && !direct_seen.contains(&(role_name.to_string(), db.to_string()))
                    {
                        lines.push(trf!("{role_name} ON {db} (inherited)", role_name = role_name, db = db));
                    }
                }
            }
        }

        lines
    }

    fn available_privileges(&self, scope: GrantScopeKind) -> &'static [Privilege] {
        match scope {
            GrantScopeKind::Database => MONGO_DB_PRIVILEGES,
            GrantScopeKind::Table | GrantScopeKind::Columns => &[],
        }
    }

    fn build_grant_sql(
        &self,
        action: GrantAction,
        role: &ServerRole,
        scope: GrantScopeKind,
        database: &str,
        _table: Option<&str>,
        _columns_csv: &str,
        privileges: &[Privilege],
    ) -> Result<String, String> {
        if scope != GrantScopeKind::Database {
            return Err(tr("MongoDB built-in roles are scoped to a database.").into());
        }
        let active_db = database.trim();
        if active_db.is_empty() {
            return Err(tr("No active database selected.").into());
        }

        let chosen: Vec<Privilege> = privileges
            .iter()
            .copied()
            .filter(|p| MONGO_DB_PRIVILEGES.contains(p))
            .collect();
        if chosen.is_empty() {
            return Err(tr("Select at least one MongoDB role.").into());
        }

        let user_db = role.host.as_deref().unwrap_or("").trim();
        let wrapper = if user_db == "admin" {
            "db.adminCommand"
        } else if user_db.is_empty() || user_db == active_db {
            "db.runCommand"
        } else {
            return Err(trf!("Switch to database `{user_db}` to modify this user's roles.", user_db = user_db));
        };

        let cmd_key = match action {
            GrantAction::Grant => "grantRolesToUser",
            GrantAction::Revoke => "revokeRolesFromUser",
        };
        let user_json = serde_json::to_string(&role.name).map_err(|e| e.to_string())?;
        let roles_arr: Vec<JsonValue> = chosen
            .iter()
            .map(|p| serde_json::json!({ "role": p.sql_keyword(), "db": active_db }))
            .collect();
        let roles_json = serde_json::to_string(&roles_arr).map_err(|e| e.to_string())?;

        Ok(format!(
            r#"{wrapper}({{"{cmd_key}":{user_json},"roles":{roles_json}}})"#
        ))
    }
}

#[cfg(test)]
mod tests {
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::{AccessMode, EngineKind};
    use manta_core::driver::{ColumnInfo, QueryResult, Value};
    use serde_json::json;

    use super::*;
    use crate::server_dashboard::{check_maintenance_access, check_session_action};

    fn mongo_cmd_result(doc: serde_json::Value) -> QueryResult {
        QueryResult {
            columns: vec![
                ColumnInfo {
                    name: "_id".into(),
                    data_type: "string".into(),
                    nullable: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "document".into(),
                    data_type: "json".into(),
                    nullable: false,
                    ..Default::default()
                },
            ],
            rows: vec![vec![Value::Null, Value::Json(doc)]],
            ..Default::default()
        }
    }

    fn mock_current_op_result() -> QueryResult {
        mongo_cmd_result(json!({
            "inprog": [
                {
                    "opid": 12345,
                    "active": true,
                    "secs_running": 4,
                    "op": "query",
                    "ns": "shop.orders",
                    "client": "127.0.0.1:54321",
                    "waitingForLock": false,
                    "effectiveUsers": [{ "user": "app", "db": "admin" }],
                    "command": { "find": "orders", "filter": { "status": "open" } }
                },
                {
                    "opid": 12346,
                    "active": true,
                    "microsecs_running": 5000,
                    "op": "command",
                    "ns": "admin.$cmd",
                    "client": "127.0.0.1:54322",
                    "waitingForLock": false,
                    "effectiveUsers": [{ "user": "manta", "db": "admin" }],
                    "command": { "currentOp": true, "allUsers": false }
                }
            ],
            "ok": 1.0
        }))
    }

    fn mock_server_status() -> QueryResult {
        mongo_cmd_result(json!({
            "version": "7.0.12",
            "uptime": 86400,
            "connections": {
                "current": 12,
                "available": 800,
                "active": 3
            },
            "mem": {
                "resident": 256,
                "virtual": 1024
            },
            "opcounters": {
                "query": 420,
                "insert": 100,
                "update": 50,
                "delete": 10
            },
            "wiredTiger": {
                "cache": {
                    "bytes currently in the cache": 52428800,
                    "maximum bytes configured": 536870912
                }
            },
            "ok": 1.0
        }))
    }

    fn mock_db_stats() -> QueryResult {
        mongo_cmd_result(json!({
            "db": "shop",
            "collections": 7,
            "dataSize": 10485760,
            "storageSize": 16777216,
            "indexSize": 2097152,
            "ok": 1.0
        }))
    }

    fn mock_users_info() -> QueryResult {
        mongo_cmd_result(json!({
            "users": [
                {
                    "_id": "admin.root",
                    "user": "root",
                    "db": "admin",
                    "roles": [
                        { "role": "root", "db": "admin" }
                    ]
                },
                {
                    "_id": "shop.analyst",
                    "user": "analyst",
                    "db": "shop",
                    "roles": [
                        { "role": "read", "db": "shop" }
                    ]
                }
            ],
            "ok": 1.0
        }))
    }

    #[test]
    fn parses_current_op_server_status_and_db_stats() {
        for q in [
            MONGO_DASHBOARD.sessions_query().unwrap(),
            MONGO_DASHBOARD.metrics_query().unwrap(),
            MONGO_DASHBOARD.optional_status_query().unwrap(),
        ] {
            assert_eq!(
                QueryClassifier::classify(EngineKind::MongoDb, q).kind,
                StatementKind::Read,
                "query should classify as Read: {q}"
            );
        }

        let sessions = MONGO_DASHBOARD.parse_sessions(&mock_current_op_result());
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "12345");
        assert_eq!(sessions[0].user, "app");
        assert_eq!(sessions[0].database, "shop");
        assert_eq!(sessions[0].duration_secs, Some(4.0));
        assert!(sessions[0].is_active);
        assert!(!sessions[0].is_self);
        assert!(sessions[1].is_self);
        assert!(sessions.iter().any(|s| s.is_self));

        let kill_cmd = MONGO_DASHBOARD
            .build_session_action_sql(SessionAction::CancelQuery, "12345")
            .unwrap();
        assert_eq!(kill_cmd, r#"db.adminCommand({"killOp": 1, "op": 12345})"#);
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, &kill_cmd).kind,
            StatementKind::Write
        );
        assert_eq!(
            MONGO_DASHBOARD
                .build_session_action_sql(SessionAction::TerminateSession, "12345")
                .as_deref(),
            Some(r#"db.adminCommand({"killOp": 1, "op": 12345})"#)
        );
        assert_eq!(
            MONGO_DASHBOARD.build_session_action_sql(SessionAction::CancelQuery, "bad"),
            None
        );
        assert_eq!(
            MONGO_DASHBOARD.build_session_action_sql(SessionAction::CancelQuery, "0"),
            None
        );

        let metrics = MONGO_DASHBOARD.parse_metrics(
            &sessions,
            Some(&mock_server_status()),
            Some(&mock_db_stats()),
        );
        assert_eq!(metrics.server_version.as_deref(), Some("7.0.12"));
        assert_eq!(metrics.uptime_secs, Some(86400));
        assert_eq!(metrics.total_connections, 12);
        assert_eq!(metrics.max_connections, Some(812));
        assert_eq!(metrics.active_connections, 3);
        assert!(metrics.extra.iter().any(|(k, _)| k == "Resident RAM"));
        assert!(metrics.extra.iter().any(|(k, _)| k == "WT Cache"));
        assert!(metrics.extra.iter().any(|(k, _)| k == "Op Counters"));
        assert!(metrics.extra.iter().any(|(k, _)| k == "DB Data Size"));
        assert!(metrics.extra.iter().any(|(k, _)| k == "Collections"));
    }

    #[test]
    fn scopes_user_grants_to_admin_and_active_db_only() {
        let admin_user = ServerRole {
            name: "alice".into(),
            host: Some("admin".into()),
            ..Default::default()
        };
        let cmd = MONGO_DASHBOARD
            .build_grant_sql(
                GrantAction::Grant,
                &admin_user,
                GrantScopeKind::Database,
                "shop",
                None,
                "",
                &[Privilege::MongoReadWrite],
            )
            .unwrap();
        assert!(cmd.starts_with("db.adminCommand("));
        assert!(cmd.contains(r#""grantRolesToUser":"alice""#));
        assert!(cmd.contains(r#""db":"shop""#));
        assert!(cmd.contains(r#""role":"readWrite""#));
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, &cmd).kind,
            StatementKind::Write
        );

        let active_db_user = ServerRole {
            name: "carol".into(),
            host: Some("shop".into()),
            ..Default::default()
        };
        let revoke = MONGO_DASHBOARD
            .build_grant_sql(
                GrantAction::Revoke,
                &active_db_user,
                GrantScopeKind::Database,
                "shop",
                None,
                "",
                &[Privilege::MongoRead],
            )
            .unwrap();
        assert!(revoke.starts_with("db.runCommand("));
        assert!(revoke.contains(r#""revokeRolesFromUser":"carol""#));
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, &revoke).kind,
            StatementKind::Write
        );

        let other_db_user = ServerRole {
            name: "bob".into(),
            host: Some("billing".into()),
            ..Default::default()
        };
        let err = MONGO_DASHBOARD
            .build_grant_sql(
                GrantAction::Grant,
                &other_db_user,
                GrantScopeKind::Database,
                "shop",
                None,
                "",
                &[Privilege::MongoRead],
            )
            .unwrap_err();
        assert!(err.contains("billing"));
    }

    #[test]
    fn parses_users_info_roles_and_role_grants() {
        let primary_q = MONGO_DASHBOARD.roles_query().unwrap();
        let fallback_q = MONGO_DASHBOARD.fallback_roles_query().unwrap();
        assert_eq!(
            primary_q,
            r#"db.adminCommand({"usersInfo": {"forAllDBs": true}})"#
        );
        assert_eq!(fallback_q, r#"db.runCommand({"usersInfo": 1})"#);
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, primary_q).kind,
            StatementKind::Read
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, fallback_q).kind,
            StatementKind::Read
        );

        let roles = MONGO_DASHBOARD.parse_roles(&mock_users_info());
        assert_eq!(roles.len(), 2);
        let root = roles.iter().find(|r| r.name == "root").unwrap();
        assert_eq!(root.host.as_deref(), Some("admin"));
        assert!(root.is_superuser);
        assert!(root.can_create_role);

        let analyst = roles.iter().find(|r| r.name == "analyst").unwrap();
        assert_eq!(analyst.host.as_deref(), Some("shop"));
        assert!(!analyst.is_superuser);

        let root_grants_q = MONGO_DASHBOARD.role_grants_query_for_db(root, "shop").unwrap();
        assert_eq!(
            root_grants_q,
            r#"db.adminCommand({"usersInfo": "root", "showPrivileges": true})"#
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, &root_grants_q).kind,
            StatementKind::Read
        );

        let analyst_grants_q = MONGO_DASHBOARD
            .role_grants_query_for_db(analyst, "shop")
            .unwrap();
        assert_eq!(
            analyst_grants_q,
            r#"db.runCommand({"usersInfo": "analyst", "showPrivileges": true})"#
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, &analyst_grants_q).kind,
            StatementKind::Read
        );

        let third_db_user = ServerRole {
            name: "bob".into(),
            host: Some("billing".into()),
            ..Default::default()
        };
        let third_grants_q = MONGO_DASHBOARD
            .role_grants_query_for_db(&third_db_user, "shop")
            .unwrap();
        assert!(third_grants_q.starts_with("db.adminCommand("));
        assert!(third_grants_q.contains(r#""db": "billing""#));
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, &third_grants_q).kind,
            StatementKind::Read
        );

        let grants = MONGO_DASHBOARD.parse_role_grants(&mongo_cmd_result(json!({
            "users": [{
                "user": "analyst",
                "db": "shop",
                "roles": [{ "role": "read", "db": "shop" }],
                "inheritedRoles": [
                    { "role": "read", "db": "shop" },
                    { "role": "readAnyDatabase", "db": "admin" }
                ]
            }],
            "ok": 1.0
        })));
        assert_eq!(
            grants,
            vec!["read ON shop", "readAnyDatabase ON admin (inherited)"]
        );
    }

    #[test]
    fn maintenance_ops_and_read_only_safety() {
        assert_eq!(
            MONGO_DASHBOARD.available_ops(),
            &[
                MaintenanceOp::MongoValidate,
                MaintenanceOp::MongoCollStats,
                MaintenanceOp::MongoCompact,
            ]
        );
        assert!(MaintenanceOp::MongoValidate.is_read_only());
        assert!(MaintenanceOp::MongoCollStats.is_read_only());
        assert!(!MaintenanceOp::MongoCompact.is_read_only());
        assert!(check_maintenance_access(AccessMode::ReadOnly, MaintenanceOp::MongoValidate).is_ok());
        assert!(check_maintenance_access(AccessMode::ReadOnly, MaintenanceOp::MongoCollStats).is_ok());
        assert!(check_maintenance_access(AccessMode::ReadOnly, MaintenanceOp::MongoCompact).is_err());
        assert!(check_session_action(AccessMode::ReadOnly, false).is_err());

        let validate = MONGO_DASHBOARD
            .build_maintenance_sql(
                MaintenanceOp::MongoValidate,
                &MaintenanceScope::Table("orders".into()),
                "shop",
            )
            .unwrap();
        assert_eq!(validate, r#"db.runCommand({"validate": "orders"})"#);
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, &validate).kind,
            StatementKind::Read
        );

        let stats = MONGO_DASHBOARD
            .build_maintenance_sql(
                MaintenanceOp::MongoCollStats,
                &MaintenanceScope::Table("orders".into()),
                "shop",
            )
            .unwrap();
        assert_eq!(stats, r#"db.runCommand({"collStats": "orders"})"#);
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, &stats).kind,
            StatementKind::Read
        );

        let compact = MONGO_DASHBOARD
            .build_maintenance_sql(
                MaintenanceOp::MongoCompact,
                &MaintenanceScope::Table("orders".into()),
                "shop",
            )
            .unwrap();
        assert_eq!(compact, r#"db.runCommand({"compact": "orders"})"#);
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, &compact).kind,
            StatementKind::Write
        );

        assert!(
            MONGO_DASHBOARD
                .build_maintenance_sql(
                    MaintenanceOp::MongoCompact,
                    &MaintenanceScope::Database,
                    "shop",
                )
                .is_err()
        );
    }
}
