//! Redis Server Dashboard dialect: `CLIENT LIST`, `INFO`, slow log, saves and ACL users.

use std::collections::HashMap;

use chrono::{Local, TimeZone as _};
use manta_core::driver::{QueryResult, Value};
use manta_core::keyvalue::KvBytes;
use serde_json::Value as JsonValue;

use super::dialect::{DashboardDialect, base_metrics};
use super::{
    GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind, Privilege,
    ServerMetrics, ServerRole, ServerSession, SessionAction, format_bytes, format_uptime, val_str,
};

pub struct RedisDashboard;

pub static REDIS_DASHBOARD: RedisDashboard = RedisDashboard;

/// The name that Manta gives its connections (`Connector::handshake`).
const OWN_CLIENT_NAME: &str = "manta";

const REDIS_OPS: &[MaintenanceOp] = &[
    MaintenanceOp::RedisSlowLog,
    MaintenanceOp::RedisMemoryDoctor,
    MaintenanceOp::RedisSlowLogReset,
    MaintenanceOp::RedisBgSave,
    MaintenanceOp::RedisRewriteAof,
];

const REDIS_PRIVILEGES: &[Privilege] = &[
    Privilege::RedisRead,
    Privilege::RedisWrite,
    Privilege::RedisAdmin,
    Privilege::RedisDangerous,
];

/// One line of `CLIENT LIST`. No value holds a space, but a value may hold `=`.
fn parse_client(line: &str) -> Option<ServerSession> {
    let fields: Vec<(&str, &str)> =
        line.split_whitespace().filter_map(|field| field.split_once('=')).collect();
    let get = |name: &str| fields.iter().find(|(n, _)| *n == name).map_or("", |(_, v)| *v);
    let id = get("id");
    if id.is_empty() {
        return None;
    }
    let is_active = get("idle") == "0";
    let flags = get("flags");
    let state = [
        ('S', "replica"),
        ('M', "primary"),
        ('O', "monitor"),
        ('P', "pubsub"),
        ('b', "blocked"),
    ]
    .into_iter()
    .find_map(|(flag, state)| flags.contains(flag).then_some(state))
    .unwrap_or(if is_active { "active" } else { "idle" });

    let first = ["name", "cmd", "addr", "idle"];
    let own_column = ["id", "user", "db", "age"];
    let details = first.iter().map(|name| (*name, get(name))).chain(
        fields
            .iter()
            .copied()
            .filter(|(name, _)| !first.contains(name) && !own_column.contains(name)),
    );
    Some(ServerSession {
        id: id.into(),
        user: get("user").into(),
        database: format!("db{}", get("db")),
        state: state.into(),
        command: get("cmd").into(),
        duration_secs: get("age").parse().ok(),
        wait_event: None,
        client_addr: Some(get("addr")).filter(|a| !a.is_empty()).map(String::from),
        query: details
            .filter(|(_, value)| !value.is_empty())
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join(" "),
        is_self: get("name") == OWN_CLIENT_NAME,
        is_active,
    })
}

/// One line of `ACL LIST`: `user <name> on|off <rules>`.
fn parse_acl_user(cell: &Value) -> Option<ServerRole> {
    let line = match cell {
        Value::Text(line) => line.as_bytes(),
        Value::Bytes(line) => line,
        _ => return None,
    };
    let mut words = line.split(|b| *b == b' ').skip(1);
    let name = KvBytes(words.next()?.to_vec()).display();
    let rules: Vec<&[u8]> = words.collect();
    Some(ServerRole {
        name,
        can_login: rules.contains(&&b"on"[..]),
        is_superuser: rules.contains(&&b"+@all"[..]) && !rules.iter().any(|r| r.starts_with(b"-")),
        ..Default::default()
    })
}

/// `name` is in its [`KvBytes::display`] form.
fn user_token(name: &str) -> Result<String, String> {
    let bytes = KvBytes::parse_display(name).map_err(|e| e.to_string())?;
    Ok(bytes.to_token())
}

/// The texts in `value`, which `ACL GETUSER` nests differently from version to version.
fn words(value: &JsonValue) -> Vec<&str> {
    match value {
        JsonValue::String(s) if !s.is_empty() => vec![s],
        JsonValue::Array(items) => items.iter().flat_map(words).collect(),
        _ => Vec::new(),
    }
}

fn format_micros(micros: i64) -> String {
    match micros {
        ..1_000 => format!("{micros} µs"),
        1_000..1_000_000 => format!("{:.1} ms", micros as f64 / 1e3),
        _ => format!("{:.1} s", micros as f64 / 1e6),
    }
}

/// Time, duration, client and command of a `SLOWLOG GET` entry.
fn slow_log_entry(cell: &Value) -> Option<[String; 4]> {
    let Value::Json(JsonValue::Array(entry)) = cell else {
        return None;
    };
    let text = |i: usize| entry.get(i).and_then(JsonValue::as_str).unwrap_or_default();
    let time = Local.timestamp_opt(entry.get(1)?.as_i64()?, 0).single()?;
    let token = |arg: &JsonValue| {
        let arg = arg.as_str()?;
        // The server's note about arguments that it left out.
        if arg.starts_with("... (") {
            return Some(arg.to_string());
        }
        // The driver sends text as it is, and only binary in the quoted form.
        let binary = KvBytes::parse_display(arg)
            .ok()
            .filter(|bytes| bytes.as_utf8().is_none() && bytes.display() == arg);
        Some(binary.unwrap_or_else(|| KvBytes(arg.into())).to_token())
    };
    Some([
        time.format("%Y-%m-%d %H:%M:%S").to_string(),
        format_micros(entry.get(2)?.as_i64()?),
        match text(5) {
            "" => text(4).to_string(),
            name => format!("{} ({name})", text(4)),
        },
        entry.get(3)?.as_array()?.iter().map(token).collect::<Option<Vec<_>>>()?.join(" "),
    ])
}

fn slow_log_lines(result: &QueryResult) -> Vec<String> {
    if result.rows.is_empty() {
        return vec!["The slow log is empty.".into()];
    }
    // An entry that cannot be read is shown as it came.
    let raw = |row: &Vec<Value>| row.last().map(Value::to_string).unwrap_or_default();
    let entries: Vec<_> = result
        .rows
        .iter()
        .map(|row| row.get(1).and_then(slow_log_entry).ok_or_else(|| raw(row)))
        .collect();
    let header = ["Time", "Duration", "Client", "Command"].map(String::from);
    let client = entries.iter().flatten().map(|e| e[2].chars().count()).max().unwrap_or(0).max(6);
    std::iter::once(Ok(header))
        .chain(entries)
        .map(|entry| match entry {
            Ok([time, duration, addr, command]) => {
                format!("{time:<19}  {duration:>9}  {addr:<client$}  {command}")
            }
            Err(raw) => raw,
        })
        .collect()
}

impl DashboardDialect for RedisDashboard {
    fn supports_sessions(&self) -> bool {
        true
    }

    fn supports_users_roles(&self) -> bool {
        true
    }

    fn sessions_query(&self) -> Option<&'static str> {
        Some("CLIENT LIST")
    }

    fn metrics_query(&self) -> Option<&'static str> {
        Some("INFO")
    }

    fn metrics_row_limit(&self) -> Option<usize> {
        None
    }

    fn parse_sessions(&self, result: &QueryResult) -> Vec<ServerSession> {
        result
            .rows
            .iter()
            .flat_map(|row| val_str(row, 0).lines().filter_map(parse_client).collect::<Vec<_>>())
            .collect()
    }

    /// Leaves out what the server does not send.
    fn parse_metrics(
        &self,
        sessions: &[ServerSession],
        primary: Option<&QueryResult>,
        _status: Option<&QueryResult>,
    ) -> ServerMetrics {
        let mut metrics = base_metrics(sessions);
        let info: HashMap<String, String> = primary
            .into_iter()
            .flat_map(|info| &info.rows)
            .map(|row| (val_str(row, 1), val_str(row, 2)))
            .collect();
        let text = |name: &str| info.get(name).map(String::as_str);
        let number = |name: &str| text(name)?.parse::<u64>().ok();

        if let Some(clients) = number("connected_clients") {
            metrics.total_connections = clients;
        }
        metrics.max_connections = number("maxclients");
        metrics.uptime_secs = number("uptime_in_seconds");
        metrics.server_version = text("redis_version").map(|v| format!("Redis {v}"));

        let memory = number("used_memory").map(|used| {
            match number("maxmemory").filter(|max| *max > 0) {
                Some(max) => format!("{} / {}", format_bytes(used), format_bytes(max)),
                None => format_bytes(used),
            }
        });
        let hit_rate = number("keyspace_hits").zip(number("keyspace_misses")).and_then(|(hits, misses)| {
            let reads = hits.saturating_add(misses);
            (reads > 0).then(|| {
                let percent = format!("{:.1}", hits as f64 * 100.0 / reads as f64);
                format!("{}%", percent.trim_end_matches(".0"))
            })
        });
        let role = match text("role") {
            Some("master") => Some(match number("connected_slaves") {
                None | Some(0) => "primary".to_string(),
                Some(1) => "primary, 1 replica".to_string(),
                Some(n) => format!("primary, {n} replicas"),
            }),
            Some("slave") => text("master_host")
                .zip(text("master_port"))
                .map(|(host, port)| format!("replica of {host}:{port}")),
            other => other.map(String::from),
        };
        let last_save = if text("rdb_bgsave_in_progress") == Some("1") {
            Some("running".to_string())
        } else {
            number("server_time_usec").zip(number("rdb_last_save_time")).map(|(now, saved)| {
                let age = (now / 1_000_000).saturating_sub(saved);
                // Until the first save, `rdb_last_save_time` is the start of the server.
                match metrics.uptime_secs {
                    Some(uptime) if age + 1 >= uptime => "none since start".to_string(),
                    _ => format!("{} ago", format_uptime(age)),
                }
            })
        };
        let aof = text("aof_enabled").map(|on| if on == "1" { "on" } else { "off" }.to_string());
        metrics.extra = [
            ("Memory", memory),
            ("Ops/s", text("instantaneous_ops_per_sec").map(String::from)),
            ("Hit rate", hit_rate),
            ("Role", role),
            ("Last save", last_save),
            ("Unsaved changes", text("rdb_changes_since_last_save").map(String::from)),
            ("AOF", aof),
        ]
        .into_iter()
        .filter_map(|(label, value)| Some((label.to_string(), value?)))
        .collect();

        metrics.problems = [
            ("rdb_last_bgsave_status", "err", "The last RDB save failed."),
            ("aof_last_write_status", "err", "The last write to the AOF failed."),
            ("aof_last_bgrewrite_status", "err", "The last AOF rewrite failed."),
            ("master_link_status", "down", "The link to the primary is down."),
        ]
        .into_iter()
        .filter(|(name, bad, _)| text(name) == Some(bad))
        .map(|(_, _, problem)| problem.to_string())
        .collect();
        metrics
    }

    fn build_session_action_sql(&self, action: SessionAction, id: &str) -> Option<String> {
        let id = id.parse::<u64>().ok().filter(|id| *id > 0)?;
        match action {
            SessionAction::CancelQuery => None,
            SessionAction::TerminateSession => Some(format!("CLIENT KILL ID {id}")),
        }
    }

    fn session_action_problem(&self, id: &str, result: &QueryResult) -> Option<String> {
        // The server never closes the connection that sends the command.
        (val_str(result.rows.first()?, 0) == "0").then(|| {
            format!(
                "No client was disconnected. Client {id} has already gone, or it is Manta's own connection."
            )
        })
    }

    fn available_ops(&self) -> &'static [MaintenanceOp] {
        REDIS_OPS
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
        match op {
            MaintenanceOp::RedisSlowLog => Ok("SLOWLOG GET 100".into()),
            MaintenanceOp::RedisMemoryDoctor => Ok("MEMORY DOCTOR".into()),
            MaintenanceOp::RedisSlowLogReset => Ok("SLOWLOG RESET".into()),
            MaintenanceOp::RedisBgSave => Ok("BGSAVE".into()),
            MaintenanceOp::RedisRewriteAof => Ok("BGREWRITEAOF".into()),
            other => Err(format!("{} is not supported on Redis.", other.label())),
        }
    }

    fn format_output(&self, op: MaintenanceOp, result: &QueryResult) -> Vec<String> {
        if op == MaintenanceOp::RedisSlowLog {
            return slow_log_lines(result);
        }
        result.rows.iter().map(|row| val_str(row, 0).trim().to_string()).collect()
    }

    fn roles_query(&self) -> Option<&'static str> {
        Some("ACL LIST")
    }

    fn parse_roles(&self, result: &QueryResult) -> Vec<ServerRole> {
        result.rows.iter().filter_map(|row| parse_acl_user(row.get(1)?)).collect()
    }

    fn users_error(&self, error: String) -> String {
        let lower = error.to_lowercase();
        if lower.contains("err unknown command") || lower.contains("err unknown subcommand") {
            "This server does not support ACL users.".into()
        } else {
            error
        }
    }

    fn role_grants_query(&self, role: &ServerRole) -> Option<String> {
        Some(format!("ACL GETUSER {}", user_token(&role.name).ok()?))
    }

    fn parse_role_grants(&self, result: &QueryResult) -> Vec<String> {
        let cells: Vec<JsonValue> = result
            .rows
            .iter()
            .filter_map(|row| match row.get(1)? {
                Value::Json(json) => Some(json.clone()),
                Value::Bytes(b) => Some(KvBytes(b.clone()).display().into()),
                other => Some(other.to_string().into()),
            })
            .collect();
        if !self.role_exists(result) {
            return vec!["This user no longer exists.".into()];
        }
        let or_none = |text: String| if text.is_empty() { "none".into() } else { text };
        let mut lines = Vec::new();
        for [name, value] in cells.as_chunks().0 {
            let texts = words(value);
            match name.as_str().unwrap_or_default() {
                "flags" => lines.push(format!("Flags: {}", texts.join(" "))),
                // Only the number: the reply holds the hashes.
                "passwords" if texts.is_empty() => lines.push("Passwords: none".into()),
                "passwords" => lines.push(format!("Passwords: {}", texts.len())),
                "commands" => lines.push(format!("Commands: {}", or_none(texts.join(" ")))),
                "keys" => lines.push(format!("Keys: {}", or_none(texts.join(" ")))),
                "channels" => lines.push(format!("Channels: {}", or_none(texts.join(" ")))),
                "selectors" => {
                    for selector in value.as_array().into_iter().flatten() {
                        let pairs = selector.as_array().map(Vec::as_slice).unwrap_or_default();
                        let rules: Vec<&str> =
                            pairs.as_chunks::<2>().0.iter().flat_map(|[_, v]| words(v)).collect();
                        lines.push(format!("Selector: {}", rules.join(" ")));
                    }
                }
                _ => {}
            }
        }
        lines
    }

    fn available_privileges(&self, scope: GrantScopeKind) -> &'static [Privilege] {
        match scope {
            GrantScopeKind::Database => REDIS_PRIVILEGES,
            GrantScopeKind::Table | GrantScopeKind::Columns => &[],
        }
    }

    fn connected_user_query(&self) -> Option<&'static str> {
        Some("ACL WHOAMI")
    }

    fn parse_connected_user(&self, result: &QueryResult) -> Option<String> {
        match result.rows.first()?.first()? {
            Value::Text(name) => Some(KvBytes(name.clone().into_bytes()).display()),
            Value::Bytes(name) => Some(KvBytes(name.clone()).display()),
            _ => None,
        }
    }

    /// `ACL SETUSER` creates a user that does not exist.
    fn role_check_query(&self, role: &ServerRole) -> Option<String> {
        self.role_grants_query(role)
    }

    /// `ACL GETUSER` answers nil for a user that does not exist.
    fn role_exists(&self, result: &QueryResult) -> bool {
        result.rows.iter().any(|row| row.len() > 1)
    }

    fn grants_change_roles(&self) -> bool {
        true
    }

    fn grant_note(&self) -> Option<&'static str> {
        Some(
            "These rights hold for the whole server, not for one database. Changes last until the \
             server restarts unless they are saved with ACL SAVE or CONFIG REWRITE.",
        )
    }

    fn grant_warning(
        &self,
        action: GrantAction,
        role: &ServerRole,
        connected_user: Option<&str>,
    ) -> Option<String> {
        let who = match connected_user {
            _ if action == GrantAction::Grant => return None,
            Some(connected) if connected != role.name => return None,
            Some(connected) => format!("Manta is connected as {connected}."),
            None => format!(
                "Manta could not find out which user it is connected as. It may be {}.",
                role.name
            ),
        };
        Some(format!(
            "{who} Without these rights, this connection may stop working, and you may not be able \
             to grant them again from here."
        ))
    }

    fn build_grant_sql(
        &self,
        action: GrantAction,
        role: &ServerRole,
        scope: GrantScopeKind,
        _database: &str,
        _table: Option<&str>,
        _columns_csv: &str,
        privileges: &[Privilege],
    ) -> Result<String, String> {
        let valid = self.available_privileges(scope);
        let sign = match action {
            GrantAction::Grant => '+',
            GrantAction::Revoke => '-',
        };
        let rules: Vec<String> = privileges
            .iter()
            .filter(|p| valid.contains(p))
            .map(|p| format!("{sign}{}", p.sql_keyword()))
            .collect();
        if rules.is_empty() {
            return Err("Select at least one command category.".into());
        }
        Ok(format!("ACL SETUSER {} {}", user_token(&role.name)?, rules.join(" ")))
    }
}

#[cfg(test)]
mod tests {
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::{AccessMode, EngineKind};
    use manta_core::driver::ColumnInfo;
    use serde_json::json;

    use super::*;
    use crate::server_dashboard::{
        build_grant_sql, build_maintenance_sql, build_session_action_sql, check_grant_access,
        check_maintenance_access, check_session_action, connected_user_query, grant_warning,
        grants_change_roles, metrics_row_limit, parse_connected_user, role_check_query, role_exists,
        session_action_problem, users_error,
    };

    const ENGINE: EngineKind = EngineKind::Redis;

    /// From Redis 8, Redis 6.2 and a client that waits in `BLPOP`.
    const CLIENTS: &str = "\
id=11 addr=127.0.0.1:47366 laddr=127.0.0.1:6379 fd=22 name=manta age=5 idle=0 flags=N db=0 sub=0 cmd=client|list user=default redir=-1 resp=2 lib-name= lib-ver=\n\
id=12 addr=10.0.0.7:51000 laddr=127.0.0.1:6379 fd=23 name=job=mail=1 age=3700 idle=60 flags=N db=3 sub=0 cmd=get user=bob redir=-1 resp=2 lib-name=redis-py(a=b) lib-ver=5\n\
id=3 addr=127.0.0.1:47440 fd=8 name= age=1 idle=1 flags=b db=0 cmd=blpop\n";

    const INFO: &str = "\
Server redis_version 8.0.1
Server uptime_in_seconds 7200
Server server_time_usec 1798385367395592
Clients connected_clients 12
Clients maxclients 10000
Memory used_memory 1572864
Memory maxmemory 0
Persistence rdb_changes_since_last_save 5
Persistence rdb_bgsave_in_progress 0
Persistence rdb_last_save_time 1798381767
Persistence rdb_last_bgsave_status ok
Persistence aof_enabled 1
Persistence aof_last_write_status ok
Stats instantaneous_ops_per_sec 42
Stats keyspace_hits 3
Stats keyspace_misses 1
Replication role master
Replication connected_slaves 2";

    fn result(columns: &[&str], rows: Vec<Vec<Value>>) -> QueryResult {
        QueryResult {
            columns: columns
                .iter()
                .map(|name| ColumnInfo {
                    name: name.to_string(),
                    ..Default::default()
                })
                .collect(),
            rows,
            ..Default::default()
        }
    }

    fn text(s: &str) -> Value {
        Value::Text(s.into())
    }

    fn reply(value: Value) -> QueryResult {
        result(&["reply"], vec![vec![value]])
    }

    fn list(items: Vec<Value>) -> QueryResult {
        let row = |(i, item)| vec![Value::Int(i as i64), item];
        result(&["index", "value"], items.into_iter().enumerate().map(row).collect())
    }

    fn info(lines: &str) -> QueryResult {
        let row = |line: &str| line.splitn(3, ' ').map(text).collect();
        result(&["section", "name", "value"], lines.lines().map(row).collect())
    }

    fn metrics(lines: &str) -> ServerMetrics {
        REDIS_DASHBOARD.parse_metrics(&[], Some(&info(lines)), None)
    }

    fn extra<'a>(metrics: &'a ServerMetrics, label: &str) -> Option<&'a str> {
        metrics.extra.iter().find(|(l, _)| l == label).map(|(_, value)| value.as_str())
    }

    fn user(name: &str) -> ServerRole {
        ServerRole {
            name: name.into(),
            ..Default::default()
        }
    }

    fn grant(
        action: GrantAction,
        name: &str,
        scope: GrantScopeKind,
        privileges: &[Privilege],
    ) -> Result<String, String> {
        build_grant_sql(ENGINE, action, &user(name), scope, "db0", None, "", privileges)
    }

    #[test]
    fn parses_client_list() {
        let sessions = REDIS_DASHBOARD.parse_sessions(&reply(text(CLIENTS)));
        assert_eq!(sessions.len(), 3);

        let own = &sessions[0];
        assert_eq!((own.id.as_str(), own.is_self, own.is_active), ("11", true, true));
        assert_eq!((own.state.as_str(), own.command.as_str()), ("active", "client|list"));

        let job = &sessions[1];
        assert_eq!((job.id.as_str(), job.user.as_str(), job.database.as_str()), ("12", "bob", "db3"));
        assert_eq!(job.client_addr.as_deref(), Some("10.0.0.7:51000"));
        assert_eq!((job.duration_secs, job.command.as_str()), (Some(3700.0), "get"));
        assert_eq!((job.is_self, job.is_active, job.state.as_str()), (false, false, "idle"));
        assert!(
            job.query.starts_with("name=job=mail=1 cmd=get addr=10.0.0.7:51000 idle=60 "),
            "{}",
            job.query
        );
        assert!(job.query.contains("lib-name=redis-py(a=b)"), "{}", job.query);

        let blocked = &sessions[2];
        assert_eq!((blocked.user.as_str(), blocked.state.as_str()), ("", "blocked"));
        assert!(!blocked.is_self && !blocked.query.contains("name="), "{}", blocked.query);
    }

    #[test]
    fn only_the_exact_name_is_manta() {
        let line = |name: &str| format!("id=1 addr=a:1 name={name} age=1 idle=1 flags=N db=0 cmd=get");
        for name in ["manta-worker", "x=manta", "Manta", ""] {
            assert!(!REDIS_DASHBOARD.parse_sessions(&reply(text(&line(name))))[0].is_self, "{name}");
        }
        assert!(REDIS_DASHBOARD.parse_sessions(&reply(text(""))).is_empty());
    }

    #[test]
    fn parses_info_metrics() {
        let found = metrics(INFO);
        assert_eq!((found.total_connections, found.max_connections), (12, Some(10_000)));
        assert_eq!(found.uptime_secs, Some(7200));
        assert_eq!(found.server_version.as_deref(), Some("Redis 8.0.1"));
        for (label, value) in [
            ("Memory", "1.5 MiB"),
            ("Ops/s", "42"),
            ("Hit rate", "75%"),
            ("Role", "primary, 2 replicas"),
            ("Last save", "1h 0m ago"),
            ("Unsaved changes", "5"),
            ("AOF", "on"),
        ] {
            assert_eq!(extra(&found, label), Some(value), "{label}");
        }
        assert!(found.problems.is_empty(), "{:?}", found.problems);

        let none = metrics("Stats keyspace_hits 0\nStats keyspace_misses 0");
        assert_eq!((none.extra, none.max_connections, none.uptime_secs), (Vec::new(), None, None));
        let unsaved = metrics(&INFO.replace("uptime_in_seconds 7200", "uptime_in_seconds 3600"));
        assert_eq!(extra(&unsaved, "Last save"), Some("none since start"));
        let limit = metrics("Memory used_memory 1024\nMemory maxmemory 2048");
        assert_eq!(extra(&limit, "Memory"), Some("1.0 KiB / 2.0 KiB"));
        let replica = metrics("Replication role slave\nReplication master_host 10.0.0.1\nReplication master_port 6379\nReplication master_link_status up");
        assert_eq!(extra(&replica, "Role"), Some("replica of 10.0.0.1:6379"));
    }

    #[test]
    fn a_failed_save_is_a_problem() {
        for line in [
            "Persistence rdb_last_bgsave_status err",
            "Persistence aof_last_write_status err",
            "Persistence aof_last_bgrewrite_status err",
            "Replication master_link_status down",
        ] {
            assert_eq!(metrics(line).problems.len(), 1, "{line}");
        }
    }

    #[test]
    fn a_metric_at_the_end_of_a_long_info_is_found() {
        let mut lines: String = (0..500).map(|i| format!("Commandstats cmd_{i} 1\n")).collect();
        lines.push_str("Stats instantaneous_ops_per_sec 42");
        let mut long = info(&lines);
        long.rows.truncate(metrics_row_limit(ENGINE).unwrap_or(usize::MAX));
        let found = REDIS_DASHBOARD.parse_metrics(&[], Some(&long), None);
        assert_eq!(extra(&found, "Ops/s"), Some("42"));
        assert_eq!(metrics_row_limit(EngineKind::Postgres), Some(1));
    }

    #[test]
    fn kill_requires_numeric_id() {
        let build = |action, id| build_session_action_sql(ENGINE, action, id);
        let kill = SessionAction::TerminateSession;
        assert_eq!(build(kill, "42").as_deref(), Some("CLIENT KILL ID 42"));
        for id in ["42 TYPE normal", "", "0", "-1", "abc", "42\nFLUSHALL"] {
            assert_eq!(build(kill, id), None, "{id}");
        }
        assert_eq!(build(SessionAction::CancelQuery, "42"), None);
        assert!(check_session_action(AccessMode::ReadOnly, false).is_err());
    }

    #[test]
    fn killing_a_client_that_has_gone_is_not_a_success() {
        assert_eq!(session_action_problem(ENGINE, "42", &reply(Value::Int(1))), None);
        let problem = session_action_problem(ENGINE, "42", &reply(Value::Int(0))).unwrap();
        assert!(problem.contains("42") && problem.contains("No client"), "{problem}");
        assert_eq!(session_action_problem(EngineKind::Postgres, "42", &reply(Value::Int(0))), None);
    }

    #[test]
    fn builds_acl_grant() {
        use GrantAction::{Grant, Revoke};
        use GrantScopeKind::{Database, Table};
        assert_eq!(
            grant(Grant, "bob", Database, &[Privilege::RedisRead]).unwrap(),
            "ACL SETUSER bob +@read"
        );
        assert_eq!(
            grant(Revoke, "bob", Database, &[Privilege::RedisRead]).unwrap(),
            "ACL SETUSER bob -@read"
        );
        assert_eq!(
            grant(Grant, "my user", Database, &[Privilege::RedisWrite, Privilege::RedisAdmin])
                .unwrap(),
            r#"ACL SETUSER "my user" +@write +@admin"#
        );
        // A name that is not text is listed, and granted to, by its exact bytes.
        assert_eq!(
            grant(Grant, r#""\xff""#, Database, &[Privilege::RedisDangerous]).unwrap(),
            r#"ACL SETUSER "\xff" +@dangerous"#
        );
        assert!(grant(Grant, "bob", Database, &[]).is_err());
        assert!(grant(Grant, "bob", Database, &[Privilege::Select]).is_err());
        assert!(grant(Grant, "bob", Table, &[Privilege::RedisRead]).is_err());
        assert!(check_grant_access(AccessMode::ReadOnly).is_err());
    }

    #[test]
    fn revoking_from_the_connected_user_warns() {
        let warns = |action, name, connected| {
            grant_warning(ENGINE, action, &user(name), connected).is_some()
        };
        assert!(warns(GrantAction::Revoke, "bob", Some("bob")));
        assert!(warns(GrantAction::Revoke, "default", Some("default")));
        assert!(!warns(GrantAction::Revoke, "default", Some("bob")));
        assert!(!warns(GrantAction::Grant, "bob", Some("bob")));
    }

    #[test]
    fn an_unknown_connected_user_warns_for_every_user() {
        for name in ["bob", "default"] {
            let warning = grant_warning(ENGINE, GrantAction::Revoke, &user(name), None).unwrap();
            assert!(warning.contains("could not find out"), "{warning}");
            assert!(warning.contains(&format!("It may be {name}.")), "{warning}");
        }
        assert_eq!(grant_warning(ENGINE, GrantAction::Grant, &user("bob"), None), None);
        assert_eq!(grant_warning(EngineKind::Postgres, GrantAction::Revoke, &user("bob"), None), None);
    }

    #[test]
    fn the_server_says_who_is_connected() {
        assert_eq!(connected_user_query(ENGINE), Some("ACL WHOAMI"));
        assert_eq!(connected_user_query(EngineKind::Postgres), None);
        let connected = |cell| parse_connected_user(ENGINE, &reply(cell));
        assert_eq!(connected(text("default")).as_deref(), Some("default"));
        // The same form as in the list of users.
        assert_eq!(connected(Value::Bytes(b"\xff".to_vec())).as_deref(), Some(r#""\xff""#));
        assert_eq!(connected(Value::Null), None);
    }

    #[test]
    fn a_change_is_only_for_a_user_that_exists() {
        assert_eq!(role_check_query(ENGINE, &user("a b")).as_deref(), Some(r#"ACL GETUSER "a b""#));
        assert!(!role_exists(ENGINE, &reply(Value::Null)));
        assert!(role_exists(ENGINE, &list(vec![text("flags"), Value::Json(json!(["on"]))])));
        assert_eq!(role_check_query(EngineKind::Postgres, &user("bob")), None);
    }

    #[test]
    fn a_change_of_rights_can_change_the_list_of_users() {
        assert!(grants_change_roles(ENGINE));
        assert!(!grants_change_roles(EngineKind::Postgres));
        assert!(!grants_change_roles(EngineKind::MongoDb));
    }

    #[test]
    fn lists_users_with_their_state() {
        let users = REDIS_DASHBOARD.parse_roles(&list(vec![
            text("user bob off <redacted> ~* resetchannels -@all +@read"),
            text("user default on nopass sanitize-payload ~* &* +@all"),
            text("user ops on <redacted> ~* &* +@all -@dangerous"),
            Value::Bytes(b"user \xff on nopass ~* &* +@all".to_vec()),
        ]));
        let seen: Vec<_> =
            users.iter().map(|u| (u.name.as_str(), u.can_login, u.is_superuser)).collect();
        assert_eq!(
            seen,
            [
                ("bob", false, false),
                ("default", true, true),
                ("ops", true, false),
                (r#""\xff""#, true, true),
            ]
        );
    }

    #[test]
    fn rights_never_show_a_password() {
        let new = list(vec![
            text("flags"),
            Value::Json(json!(["on", "sanitize-payload"])),
            text("passwords"),
            Value::Json(json!(["<redacted>", "secret-hash"])),
            text("commands"),
            text("-@all +@read"),
            text("keys"),
            text("~app:*"),
            text("channels"),
            text(""),
            text("selectors"),
            Value::Json(json!([["commands", "+get", "keys", "~x", "channels", ""]])),
        ]);
        assert_eq!(
            REDIS_DASHBOARD.parse_role_grants(&new),
            [
                "Flags: on sanitize-payload",
                "Passwords: 2",
                "Commands: -@all +@read",
                "Keys: ~app:*",
                "Channels: none",
                "Selector: +get ~x",
            ]
        );
        // Redis 6.2 lists keys and channels without their signs, and has no selectors.
        let old = list(vec![
            text("passwords"),
            Value::Json(json!([])),
            text("keys"),
            Value::Json(json!(["*"])),
        ]);
        assert_eq!(REDIS_DASHBOARD.parse_role_grants(&old), ["Passwords: none", "Keys: *"]);
        let gone = REDIS_DASHBOARD.parse_role_grants(&reply(Value::Null));
        assert_eq!(gone, ["This user no longer exists."]);
    }

    #[test]
    fn only_an_unknown_command_means_no_acl_support() {
        for error in [
            "driver error: ERR unknown command 'ACL', with args beginning with: 'LIST' ",
            "driver error: ERR Unknown subcommand or wrong number of arguments for 'LIST'",
        ] {
            assert_eq!(users_error(ENGINE, error.into()), "This server does not support ACL users.");
        }
        let refused = "authentication error: NOPERM User bob has no permissions to run the 'acl|list' command";
        assert_eq!(users_error(ENGINE, refused.into()), refused);
    }

    #[test]
    fn the_slow_log_is_one_line_per_command() {
        let entry = |args: serde_json::Value, micros: i64, name: &str| {
            Value::Json(json!([7, 1_798_385_367, micros, args, "10.0.0.7:51000", name]))
        };
        let lines = REDIS_DASHBOARD.format_output(
            MaintenanceOp::RedisSlowLog,
            &list(vec![
                entry(json!(["SET", "a b", "x\ny", "\"\\xff\"", "... (3 more arguments)"]), 12_345, "job=1"),
                entry(json!(["GET", "k"]), 15, ""),
            ]),
        );
        let time = Local.timestamp_opt(1_798_385_367, 0).unwrap().format("%Y-%m-%d %H:%M:%S");
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].starts_with("Time ") && lines[0].ends_with("Command"), "{}", lines[0]);
        let words = |line: &str| line.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            words(&lines[1]),
            format!(r#"{time} 12.3 ms 10.0.0.7:51000 (job=1) SET "a b" "x\x0ay" "\xff" ... (3 more arguments)"#)
        );
        assert_eq!(words(&lines[2]), format!("{time} 15 µs 10.0.0.7:51000 GET k"));
        assert_eq!(lines[1].find("SET"), lines[2].replace('µ', "u").find("GET"));

        let empty = REDIS_DASHBOARD.format_output(MaintenanceOp::RedisSlowLog, &list(Vec::new()));
        assert_eq!(empty, ["The slow log is empty."]);
    }

    #[test]
    fn the_slow_log_keeps_quotes_that_belong_to_the_data() {
        for (arg, shown) in [
            (r#""hello""#, r#""\"hello\"""#),
            (r#""""#, r#""\"\"""#),
            (r#""a\nb""#, r#""\"a\\nb\"""#),
            (r#""open"#, r#""\"open""#),
            // Binary, which the driver sends in its quoted form.
            (r#""\xff\"""#, r#""\xff\"""#),
        ] {
            let entry = Value::Json(json!([1, 1_798_385_367, 5, ["SET", "k", arg], "a:1", ""]));
            let lines = REDIS_DASHBOARD.format_output(MaintenanceOp::RedisSlowLog, &list(vec![entry]));
            assert!(lines[1].ends_with(&format!("  SET k {shown}")), "{}", lines[1]);
        }
    }

    #[test]
    fn a_slow_log_entry_that_cannot_be_read_is_shown_raw() {
        let odd = |entry: JsonValue| Value::Json(entry);
        let good = odd(json!([1, 1_798_385_367, 5, ["GET", "k"], "a:1", ""]));
        let show = |entries| REDIS_DASHBOARD.format_output(MaintenanceOp::RedisSlowLog, &list(entries));
        let mixed = show(vec![good, odd(json!([2, "soon", 5, ["GET", "x"]])), text("what")]);
        assert_eq!(mixed.len(), 4, "{mixed:?}");
        assert!(mixed[1].ends_with("GET k"), "{mixed:?}");
        assert_eq!(mixed[2..], [r#"[2,"soon",5,["GET","x"]]"#, "what"]);
        let only = show(vec![text("what")]);
        assert_eq!(only.last().map(String::as_str), Some("what"), "{only:?}");
        assert!(!only.iter().any(|line| line.contains("empty")), "{only:?}");
    }

    #[test]
    fn maintenance_commands_and_their_access() {
        for (op, command, reads) in [
            (MaintenanceOp::RedisSlowLog, "SLOWLOG GET 100", true),
            (MaintenanceOp::RedisMemoryDoctor, "MEMORY DOCTOR", true),
            (MaintenanceOp::RedisSlowLogReset, "SLOWLOG RESET", false),
            (MaintenanceOp::RedisBgSave, "BGSAVE", false),
            (MaintenanceOp::RedisRewriteAof, "BGREWRITEAOF", false),
        ] {
            let built = build_maintenance_sql(ENGINE, op, &MaintenanceScope::Database, "db0");
            assert_eq!(built.as_deref(), Ok(command));
            assert_eq!(op.scope_kind(ENGINE), OpScopeKind::DatabaseOnly);
            assert_eq!(op.is_read_only(), reads, "{command}");
            assert_eq!(check_maintenance_access(AccessMode::ReadOnly, op).is_ok(), reads);
        }
        assert!(MaintenanceOp::RedisBgSave.runs_in_background());
        assert!(!MaintenanceOp::RedisSlowLogReset.runs_in_background());
    }

    #[test]
    fn every_command_is_classified() {
        let grants = REDIS_DASHBOARD.role_grants_query(&user("a b")).unwrap();
        assert_eq!(grants, r#"ACL GETUSER "a b""#);
        let kind = |command: &str| QueryClassifier::classify(ENGINE, command).kind;
        for command in [
            "CLIENT LIST",
            "INFO",
            "ACL LIST",
            "ACL WHOAMI",
            "SLOWLOG GET 100",
            "MEMORY DOCTOR",
            &grants,
        ] {
            assert_eq!(kind(command), StatementKind::Read, "{command}");
        }
        for command in [
            "CLIENT KILL ID 42",
            "ACL SETUSER bob +@read",
            "SLOWLOG RESET",
            "BGSAVE",
            "BGREWRITEAOF",
        ] {
            assert_eq!(kind(command), StatementKind::Ddl, "{command}");
        }
    }
}
