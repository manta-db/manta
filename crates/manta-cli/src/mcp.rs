//! Stdio Model Context Protocol (MCP) JSON-RPC 2.0 server backed by Manta's local bridge.
//!
//! Speaks newline-delimited JSON-RPC 2.0 on stdin/stdout (`2024-11-05` and `2025-03-26`).
//! Never writes non-JSON-RPC diagnostics to stdout. Dispatches concurrent worker threads so
//! long-running `mutate` / `wait_approval` calls never block `ping` or parallel tool calls.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use manta_core::approval::ApprovalState;
use manta_core::ipc::{BridgeCapabilities, BridgeMethod, MutateOutcome};
use serde_json::{Map, Value, json};

use crate::{client, error_message};

const PROTOCOL_2025: &str = "2025-03-26";
const PROTOCOL_2024: &str = "2024-11-05";
const DEFAULT_MCP_WAIT_SECS: u64 = 30;
const MAX_MCP_WAIT_SECS: u64 = 60;

/// Configuration for one `manta mcp` stdio server process.
#[derive(Debug, Clone)]
pub struct McpConfig {
    pub socket: String,
    pub token: String,
    pub default_wait_secs: u64,
}

#[derive(Debug, Clone)]
struct SessionState {
    client_name: Option<String>,
    protocol_version: String,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            client_name: None,
            protocol_version: PROTOCOL_2024.to_string(),
        }
    }
}

/// Resolves Manta's default local bridge endpoint from environment variables, matching
/// `manta-app`'s `socket_dir(XDG_RUNTIME_DIR, dirs::data_dir())` on Unix and
/// `%APPDATA%\manta\run\bridge.sock` (mapped to a Named Pipe) on Windows.
pub fn default_socket_path(env: &HashMap<String, String>) -> Option<String> {
    default_socket_path_for_os(env, cfg!(windows))
}

pub(crate) fn default_socket_path_for_os(
    env: &HashMap<String, String>,
    is_windows: bool,
) -> Option<String> {
    if is_windows {
        let appdata = env
            .get("APPDATA")
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| {
                env.get("USERPROFILE")
                    .filter(|s| !s.is_empty())
                    .map(|u| format!(r"{u}\AppData\Roaming"))
            })?;
        let sock = PathBuf::from(format!(r"{appdata}\manta\run\bridge.sock"));
        return Some(manta_core::ipc::windows_pipe_name_for_path(&sock));
    }
    if let Some(runtime) = env.get("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        return Some(
            PathBuf::from(runtime)
                .join("manta")
                .join("bridge.sock")
                .to_string_lossy()
                .into_owned(),
        );
    }
    let data_dir = if cfg!(target_os = "macos") {
        env.get("HOME")
            .filter(|s| !s.is_empty())
            .map(|h| PathBuf::from(h).join("Library").join("Application Support"))
    } else {
        env.get("XDG_DATA_HOME")
            .filter(|s| !s.is_empty() && s.starts_with('/'))
            .map(PathBuf::from)
            .or_else(|| {
                env.get("HOME")
                    .filter(|s| !s.is_empty())
                    .map(|h| PathBuf::from(h).join(".local").join("share"))
            })
    }?;
    Some(
        data_dir
            .join("manta")
            .join("run")
            .join("bridge.sock")
            .to_string_lossy()
            .into_owned(),
    )
}

/// Parses arguments for `manta mcp [--socket <path>] [--token <token>]`.
pub fn parse_mcp_args(rest: &[String], env: &HashMap<String, String>) -> Result<McpConfig, String> {
    let mut socket: Option<String> = None;
    let mut token: Option<String> = None;
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--socket" => {
                let v = it
                    .next()
                    .ok_or_else(|| "--socket requires a path".to_string())?;
                socket = Some(v.clone());
            }
            "--token" => {
                let v = it
                    .next()
                    .ok_or_else(|| "--token requires a value".to_string())?;
                token = Some(v.clone());
            }
            other => return Err(format!("mcp: unexpected argument {other:?}")),
        }
    }

    let socket = socket
        .filter(|s| !s.is_empty())
        .or_else(|| env.get("MANTA_SOCKET").filter(|s| !s.is_empty()).cloned())
        .or_else(|| default_socket_path(env))
        .ok_or_else(|| {
            "cannot determine Manta bridge socket (set MANTA_SOCKET or HOME)".to_string()
        })?;

    let token = token
        .filter(|s| !s.is_empty())
        .or_else(|| env.get("MANTA_TOKEN").filter(|s| !s.is_empty()).cloned())
        .ok_or_else(|| {
            "MANTA_TOKEN is not set (copy the MCP config from Manta -> MCP Server)".to_string()
        })?;

    let default_wait_secs = match env.get("MANTA_WAIT_SECS").filter(|s| !s.trim().is_empty()) {
        None => DEFAULT_MCP_WAIT_SECS,
        Some(v) => v
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid MANTA_WAIT_SECS: {v:?}"))?
            .clamp(1, MAX_MCP_WAIT_SECS),
    };

    Ok(McpConfig {
        socket,
        token,
        default_wait_secs,
    })
}

/// Percent-encodes one URI path segment using RFC 3986 unreserved characters.
pub fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Percent-decodes one URI path segment.
pub fn percent_decode_segment(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = bytes
                .get(i + 1)
                .and_then(|&b| (b as char).to_digit(16))
                .ok_or_else(|| "invalid percent-encoding in URI".to_string())?;
            let lo = bytes
                .get(i + 2)
                .and_then(|&b| (b as char).to_digit(16))
                .ok_or_else(|| "invalid percent-encoding in URI".to_string())?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "invalid UTF-8 in URI segment".to_string())
}

fn write_json<W: Write>(writer: &Arc<Mutex<W>>, msg: &Value) {
    let Ok(line) = serde_json::to_string(msg) else {
        return;
    };
    let mut guard = writer.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(guard, "{line}");
    let _ = guard.flush();
}

fn rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn rpc_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

fn tool_ok(payload: Value) -> Value {
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false,
    })
}

fn tool_err(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true,
    })
}

/// Runs the MCP JSON-RPC 2.0 loop over `reader` and `writer` until EOF.
pub fn serve_mcp<R: BufRead, W: Write + Send + 'static>(
    mut reader: R,
    writer: W,
    cfg: McpConfig,
) -> Result<(), String> {
    let writer = Arc::new(Mutex::new(writer));
    let state = Arc::new(Mutex::new(SessionState::default()));
    let cfg = Arc::new(cfg);
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("stdin read failed: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                write_json(&writer, &rpc_err(Value::Null, -32700, format!("parse error: {e}")));
                continue;
            }
        };

        let Some(obj) = parsed.as_object() else {
            write_json(
                &writer,
                &rpc_err(Value::Null, -32600, "invalid request: expected JSON object"),
            );
            continue;
        };

        let has_id = obj.contains_key("id");
        let id = obj.get("id").cloned();

        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            if has_id {
                let err_id = match id {
                    Some(v @ (Value::String(_) | Value::Number(_))) => v,
                    _ => Value::Null,
                };
                write_json(
                    &writer,
                    &rpc_err(err_id, -32600, "invalid request: jsonrpc must be \"2.0\""),
                );
            }
            continue;
        }

        let Some(method) = obj.get("method").and_then(Value::as_str).map(str::to_string) else {
            if has_id {
                let err_id = match id {
                    Some(v @ (Value::String(_) | Value::Number(_))) => v,
                    _ => Value::Null,
                };
                write_json(
                    &writer,
                    &rpc_err(err_id, -32600, "invalid request: missing method"),
                );
            }
            continue;
        };

        // Notifications have no `id` member at all -> never emit a response.
        if !has_id {
            continue;
        }

        // MCP 2025-03-26 forbids `"id": null`; JSON-RPC only allows string or number IDs here.
        let req_id = match id {
            Some(v @ (Value::String(_) | Value::Number(_))) => v,
            _ => {
                write_json(
                    &writer,
                    &rpc_err(Value::Null, -32600, "invalid request: id must be a string or number"),
                );
                continue;
            }
        };

        let params = obj.get("params").cloned().unwrap_or(Value::Null);

        // Handle `initialize` synchronously before reading the next line so `client_name` and
        // `protocol_version` are guaranteed visible to an immediately pipelined `tools/list`.
        if method == "initialize" {
            let resp = handle_initialize(req_id, &params, &state);
            write_json(&writer, &resp);
            continue;
        }

        // Reap completed worker threads periodically so handles never accumulate unboundedly.
        workers.retain(|h| !h.is_finished());

        let w = writer.clone();
        let st = state.clone();
        let c = cfg.clone();
        workers.push(thread::spawn(move || {
            let resp = handle_request(req_id, &method, &params, &c, &st);
            write_json(&w, &resp);
        }));
    }

    for h in workers {
        let _ = h.join();
    }
    Ok(())
}

/// Negotiates the highest MCP protocol version supported by Manta that does not exceed the
/// client's requested version (so clients requesting e.g. `2025-06-18` still receive `2025-03-26`
/// tool annotations instead of downgrading to `2024-11-05`).
fn negotiate_protocol_version(requested: &str) -> &'static str {
    let bytes = requested.as_bytes();
    let is_iso_date = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
    if is_iso_date && requested >= PROTOCOL_2025 {
        PROTOCOL_2025
    } else {
        PROTOCOL_2024
    }
}

fn handle_initialize(id: Value, params: &Value, state: &Arc<Mutex<SessionState>>) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_2024);
    let negotiated = negotiate_protocol_version(requested);
    let client_name = params
        .get("clientInfo")
        .and_then(|ci| ci.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);

    {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.protocol_version = negotiated.to_string();
        st.client_name = client_name;
    }

    rpc_ok(
        id,
        json!({
            "protocolVersion": negotiated,
            "capabilities": {
                "tools": {},
                "resources": {},
            },
            "serverInfo": {
                "name": "manta",
                "version": env!("CARGO_PKG_VERSION"),
            },
        }),
    )
}

fn handle_request(
    id: Value,
    method: &str,
    params: &Value,
    cfg: &McpConfig,
    state: &Arc<Mutex<SessionState>>,
) -> Value {
    let (client_name, protocol_version) = {
        let st = state.lock().unwrap_or_else(|e| e.into_inner());
        (st.client_name.clone(), st.protocol_version.clone())
    };
    let include_annotations = protocol_version == PROTOCOL_2025;

    match method {
        "ping" => rpc_ok(id, json!({})),
        "tools/list" => {
            let caps = call_bridge(cfg, client_name.as_deref(), BridgeMethod::Capabilities)
                .ok()
                .and_then(|v| serde_json::from_value::<BridgeCapabilities>(v).ok());
            let tools = match caps {
                Some(BridgeCapabilities::Worktree(s)) => {
                    worktree_tools(include_annotations, s.cross_connection)
                }
                _ => workspace_tools(include_annotations),
            };
            rpc_ok(id, json!({ "tools": tools }))
        }
        "tools/call" => handle_tool_call(id, params, cfg, client_name.as_deref()),
        "resources/list" => handle_resources_list(id, cfg, client_name.as_deref()),
        "resources/templates/list" => {
            handle_resource_templates_list(id, cfg, client_name.as_deref())
        }
        "resources/read" => handle_resources_read(id, params, cfg, client_name.as_deref()),
        _ => rpc_err(id, -32601, format!("method not found: {method}")),
    }
}

fn call_bridge(
    cfg: &McpConfig,
    client_name: Option<&str>,
    method: BridgeMethod,
) -> Result<Value, String> {
    let resp = client::call_with_client(&cfg.socket, &cfg.token, client_name, method).map_err(
        |e| {
            format!(
                "{e}. Make sure the Manta desktop app is running and MCP Server is enabled."
            )
        },
    )?;
    if !resp.ok {
        let e = resp
            .error
            .ok_or_else(|| "bridge returned ok:false without an error".to_string())?;
        return Err(error_message(&e.code, e.message));
    }
    Ok(resp.data.unwrap_or(Value::Null))
}

fn opt_str(args: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("parameter {key:?} must be a string")),
    }
}

fn req_str(args: &Map<String, Value>, key: &str) -> Result<String, String> {
    match opt_str(args, key)? {
        Some(s) if !s.trim().is_empty() => Ok(s),
        _ => Err(format!("missing required string parameter {key:?}")),
    }
}

fn opt_u64(args: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("parameter {key:?} must be a non-negative integer")),
    }
}

fn opt_bool(args: &Map<String, Value>, key: &str) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("parameter {key:?} must be a boolean")),
    }
}

fn format_mutate_outcome(o: MutateOutcome) -> Value {
    match o.state {
        ApprovalState::Executed { result } => tool_ok(json!({
            "status": "executed",
            "approval_id": o.approval_id,
            "rows_affected": result.rows_affected,
            "execution_time_ms": result.execution_time_ms,
        })),
        ApprovalState::Pending => tool_ok(json!({
            "status": "pending",
            "approval_id": o.approval_id,
            "next_step": "Waiting for human approval in Manta's Approvals drawer. Call wait_approval with this approval_id to continue waiting.",
        })),
        ApprovalState::Executing { statement, edited } => tool_ok(json!({
            "status": "executing",
            "approval_id": o.approval_id,
            "statement": statement,
            "edited": edited,
            "next_step": "Approved and currently executing in Manta. Call wait_approval with this approval_id to retrieve the final result.",
        })),
        ApprovalState::Rejected { note } => {
            let msg = match note {
                Some(n) => format!("Mutation rejected by reviewer: {n}"),
                None => "Mutation rejected by reviewer".to_string(),
            };
            tool_err(msg)
        }
        ApprovalState::Failed { error } => tool_err(format!("Mutation execution failed: {error}")),
        ApprovalState::Expired => tool_err("Approval request expired before decision"),
        ApprovalState::Cancelled => tool_err("Approval request was cancelled"),
    }
}

fn handle_tool_call(
    id: Value,
    params: &Value,
    cfg: &McpConfig,
    client_name: Option<&str>,
) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return rpc_err(id, -32602, "invalid params: missing tool name");
    };
    let empty_map = Map::new();
    let args = match params.get("arguments") {
        None | Some(Value::Null) => &empty_map,
        Some(Value::Object(map)) => map,
        Some(_) => return rpc_err(id, -32602, "invalid params: arguments must be an object"),
    };

    let method = match name {
        "status" => BridgeMethod::Status,
        "list_connections" => BridgeMethod::ListConnections,
        "list_databases" => match req_str(args, "connection") {
            Ok(connection) => BridgeMethod::ListDatabases { connection },
            Err(e) => return rpc_err(id, -32602, e),
        },
        "get_schema" => {
            let object = match opt_str(args, "object") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let connection = match opt_str(args, "connection") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let database = match opt_str(args, "database") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            BridgeMethod::Schema {
                object,
                connection,
                database,
            }
        }
        "query" => {
            let query = match req_str(args, "sql") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let limit = match opt_u64(args, "limit") {
                Ok(v) => v.map(|n| n as usize),
                Err(e) => return rpc_err(id, -32602, e),
            };
            let open_tab = match opt_bool(args, "open_tab") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let connection = match opt_str(args, "connection") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let database = match opt_str(args, "database") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            BridgeMethod::Query {
                query,
                limit,
                open_tab,
                connection,
                database,
            }
        }
        "mutate" => {
            let statement = match req_str(args, "statement") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let reason = match req_str(args, "reason") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let preview = match opt_str(args, "preview") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let wait_secs = match opt_u64(args, "wait_secs") {
                Ok(v) => Some(v.unwrap_or(cfg.default_wait_secs).clamp(1, MAX_MCP_WAIT_SECS)),
                Err(e) => return rpc_err(id, -32602, e),
            };
            let connection = match opt_str(args, "connection") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let database = match opt_str(args, "database") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            BridgeMethod::Mutate {
                statement,
                reason,
                preview,
                wait_secs,
                connection,
                database,
            }
        }
        "wait_approval" => {
            let approval_id = match req_str(args, "approval_id") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let wait_secs = match opt_u64(args, "wait_secs") {
                Ok(v) => Some(v.unwrap_or(cfg.default_wait_secs).clamp(1, MAX_MCP_WAIT_SECS)),
                Err(e) => return rpc_err(id, -32602, e),
            };
            BridgeMethod::Wait {
                approval_id,
                wait_secs,
            }
        }
        "open_object" => {
            let target = match req_str(args, "object") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let connection = match opt_str(args, "connection") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            let database = match opt_str(args, "database") {
                Ok(v) => v,
                Err(e) => return rpc_err(id, -32602, e),
            };
            BridgeMethod::Open {
                target,
                connection,
                database,
            }
        }
        other => return rpc_err(id, -32602, format!("unknown tool: {other}")),
    };

    match call_bridge(cfg, client_name, method) {
        Err(msg) => rpc_ok(id, tool_err(msg)),
        Ok(data) => match name {
            "mutate" | "wait_approval" => match serde_json::from_value::<MutateOutcome>(data) {
                Ok(outcome) => rpc_ok(id, format_mutate_outcome(outcome)),
                Err(e) => rpc_ok(id, tool_err(format!("unexpected bridge response: {e}"))),
            },
            "open_object" => rpc_ok(id, tool_ok(json!({ "opened": true }))),
            _ => rpc_ok(id, tool_ok(data)),
        },
    }
}

fn handle_resources_list(id: Value, cfg: &McpConfig, client_name: Option<&str>) -> Value {
    let caps = match call_bridge(cfg, client_name, BridgeMethod::Capabilities)
        .and_then(|v| serde_json::from_value::<BridgeCapabilities>(v).map_err(|e| e.to_string()))
    {
        Ok(c) => c,
        Err(_) => return rpc_ok(id, json!({ "resources": [] })),
    };

    let mut resources = Vec::new();
    match caps {
        BridgeCapabilities::Worktree(status) => {
            resources.push(json!({
                "uri": "manta://status",
                "name": format!("{} ({})", status.connection_name, status.database),
                "description": "Active worktree connection status and access mode",
                "mimeType": "application/json",
            }));
            resources.push(json!({
                "uri": "manta://schema",
                "name": format!("{} schema", status.database),
                "description": "Tables, views, columns, indexes, and foreign keys of the active database",
                "mimeType": "application/json",
            }));
        }
        BridgeCapabilities::Workspace { connections } => {
            resources.push(json!({
                "uri": "manta://connections",
                "name": "Manta Connections",
                "description": "All enabled database connections in Manta (secret-free metadata)",
                "mimeType": "application/json",
            }));
            for conn in connections {
                let db = conn
                    .default_database
                    .filter(|d| !d.trim().is_empty())
                    .or_else(|| conn.engine.implicit_default_database().map(str::to_string));
                if let Some(db) = db {
                    let uri = format!(
                        "manta://connection/{}/{}/schema",
                        percent_encode_segment(&conn.id),
                        percent_encode_segment(&db),
                    );
                    resources.push(json!({
                        "uri": uri,
                        "name": format!("{} / {} schema", conn.name, db),
                        "description": format!("Schema of database {:?} on connection {:?}", db, conn.name),
                        "mimeType": "application/json",
                    }));
                }
            }
        }
    }
    rpc_ok(id, json!({ "resources": resources }))
}

fn handle_resource_templates_list(
    id: Value,
    cfg: &McpConfig,
    client_name: Option<&str>,
) -> Value {
    let is_worktree = call_bridge(cfg, client_name, BridgeMethod::Capabilities)
        .ok()
        .and_then(|v| serde_json::from_value::<BridgeCapabilities>(v).ok())
        .is_some_and(|c| matches!(c, BridgeCapabilities::Worktree(_)));
    let templates = if is_worktree {
        vec![]
    } else {
        vec![json!({
            "uriTemplate": "manta://connection/{connection}/{database}/schema",
            "name": "Database Schema",
            "description": "Schema (tables, columns, indexes, foreign keys) for any enabled connection and database (percent-encode segments containing '/' or spaces)",
            "mimeType": "application/json",
        })]
    };
    rpc_ok(id, json!({ "resourceTemplates": templates }))
}

fn handle_resources_read(
    id: Value,
    params: &Value,
    cfg: &McpConfig,
    client_name: Option<&str>,
) -> Value {
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return rpc_err(id, -32602, "invalid params: missing resource uri");
    };

    let method = if uri == "manta://connections" {
        BridgeMethod::ListConnections
    } else if uri == "manta://status" {
        BridgeMethod::Status
    } else if uri == "manta://schema" {
        BridgeMethod::Schema {
            object: None,
            connection: None,
            database: None,
        }
    } else if let Some(rest) = uri.strip_prefix("manta://connection/") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() != 3 || parts[2] != "schema" {
            return rpc_err(id, -32002, format!("unknown resource URI: {uri}"));
        }
        let Ok(connection) = percent_decode_segment(parts[0]) else {
            return rpc_err(id, -32002, format!("invalid connection segment in URI: {uri}"));
        };
        let Ok(database) = percent_decode_segment(parts[1]) else {
            return rpc_err(id, -32002, format!("invalid database segment in URI: {uri}"));
        };
        if connection.trim().is_empty() || database.trim().is_empty() {
            return rpc_err(
                id,
                -32002,
                format!("empty connection or database segment in URI: {uri}"),
            );
        }
        BridgeMethod::Schema {
            object: None,
            connection: Some(connection),
            database: Some(database),
        }
    } else {
        return rpc_err(id, -32002, format!("unknown resource URI: {uri}"));
    };

    match call_bridge(cfg, client_name, method) {
        Ok(data) => {
            let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());
            rpc_ok(
                id,
                json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": text,
                    }]
                }),
            )
        }
        Err(msg) => rpc_err(id, -32002, msg),
    }
}

fn tool_def(
    name: &str,
    description: &str,
    input_schema: Value,
    read_only: bool,
    destructive: bool,
    include_annotations: bool,
) -> Value {
    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(name.into()));
    obj.insert("description".into(), Value::String(description.into()));
    obj.insert("inputSchema".into(), input_schema);
    if include_annotations {
        obj.insert(
            "annotations".into(),
            json!({
                "readOnlyHint": read_only,
                "destructiveHint": destructive,
            }),
        );
    }
    Value::Object(obj)
}

fn list_connections_tool(ann: bool) -> Value {
    tool_def(
        "list_connections",
        "List enabled database connections in Manta (id, name, engine, env tag, access mode, default database). Never returns secrets.",
        json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        true,
        false,
        ann,
    )
}

fn list_databases_tool(ann: bool) -> Value {
    tool_def(
        "list_databases",
        "List databases available on an enabled Manta connection.",
        json!({
            "type": "object",
            "properties": {
                "connection": { "type": "string", "description": "Connection id or unique name from list_connections" }
            },
            "required": ["connection"],
            "additionalProperties": false
        }),
        true,
        false,
        ann,
    )
}

fn workspace_tools(ann: bool) -> Vec<Value> {
    vec![
        list_connections_tool(ann),
        list_databases_tool(ann),
        tool_def(
            "get_schema",
            "Inspect tables, views, columns, primary keys, indexes, and foreign keys in a database (optionally filtered to one object), plus functions, procedures, triggers, sequences, events and macros (pass one as object to get its DDL).",
            json!({
                "type": "object",
                "properties": {
                    "connection": { "type": "string", "description": "Connection id or unique name" },
                    "database": { "type": "string", "description": "Database name (optional if connection has a default_database or is SQLite)" },
                    "object": { "type": "string", "description": "Optional table/view/routine name to inspect" }
                },
                "required": ["connection"],
                "additionalProperties": false
            }),
            true,
            false,
            ann,
        ),
        tool_def(
            "query",
            "Run a read-only query against a database (strictly enforced by Manta's read-only layer). Accepts SQL for tabular engines, MongoDB MQL (`db.<collection>.find/aggregate/countDocuments/distinct`) for MongoDB, and read-only Redis CLI commands (`GET`, `SCAN`, `HGETALL`, etc.) for Redis, Valkey, KeyDB and Dragonfly. Writes and session switches are rejected.",
            json!({
                "type": "object",
                "properties": {
                    "connection": { "type": "string", "description": "Connection id or unique name" },
                    "database": { "type": "string", "description": "Database name (optional if default_database or engine default applies)" },
                    "sql": { "type": "string", "description": "Read-only query: SQL (SELECT/WITH/EXPLAIN/SHOW/SUMMARIZE), MongoDB MQL (`db.<collection>.<op>(...)`), or Redis CLI read command" },
                    "limit": { "type": "integer", "minimum": 1, "description": "Max rows to return (default 1000)" },
                    "open_tab": { "type": "boolean", "description": "Also open the result in a tab inside that database's worktree in Manta" }
                },
                "required": ["connection", "sql"],
                "additionalProperties": false
            }),
            true,
            false,
            ann,
        ),
        tool_def(
            "mutate",
            "Submit a write/DDL statement through Manta's access policy and live Approvals drawer. Accepts SQL, MongoDB MQL writes (`db.<collection>.insertOne/updateOne/deleteOne/...`), or Redis write commands (`SET`, `HSET`, `DEL`, ...). Blocked on ReadOnly connections; requires human approval on ApprovalRequired connections; returns status='pending' with approval_id if waiting exceeds wait_secs.",
            json!({
                "type": "object",
                "properties": {
                    "connection": { "type": "string", "description": "Connection id or unique name" },
                    "database": { "type": "string", "description": "Database name (optional if default_database or engine default applies)" },
                    "statement": { "type": "string", "description": "Write/DDL statement: SQL, MongoDB MQL write, or Redis CLI write command" },
                    "reason": { "type": "string", "description": "Short explanation shown to the human reviewer in Manta's Approvals drawer" },
                    "preview": { "type": "string", "description": "Optional read-only preview query (SQL SELECT, MongoDB find, or Redis GET/TTL) shown alongside the approval card" },
                    "wait_secs": { "type": "integer", "minimum": 1, "maximum": 60, "description": "Seconds to wait for approval before returning pending (default 30)" }
                },
                "required": ["connection", "statement", "reason"],
                "additionalProperties": false
            }),
            false,
            true,
            ann,
        ),
        tool_def(
            "wait_approval",
            "Continue waiting for a pending or executing approval submitted by mutate.",
            json!({
                "type": "object",
                "properties": {
                    "approval_id": { "type": "string", "description": "Approval id returned by mutate" },
                    "wait_secs": { "type": "integer", "minimum": 1, "maximum": 60, "description": "Seconds to wait before returning pending/executing (default 30)" }
                },
                "required": ["approval_id"],
                "additionalProperties": false
            }),
            false,
            false,
            ann,
        ),
        tool_def(
            "open_object",
            "Open a table or view tab inside that database's worktree in the Manta desktop UI.",
            json!({
                "type": "object",
                "properties": {
                    "connection": { "type": "string", "description": "Connection id or unique name" },
                    "database": { "type": "string", "description": "Database name (optional if default_database is set)" },
                    "object": { "type": "string", "description": "Table or view name to open" }
                },
                "required": ["connection", "object"],
                "additionalProperties": false
            }),
            true,
            false,
            ann,
        ),
    ]
}

fn worktree_tools(ann: bool, cross: bool) -> Vec<Value> {
    let mut tools = vec![
        tool_def(
            "status",
            "Show the active worktree's connection name, engine, database, environment tag, and access mode.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            true,
            false,
            ann,
        ),
        tool_def(
            "get_schema",
            "Inspect tables, views, columns, primary keys, indexes, and foreign keys in the active database, plus functions, procedures, triggers, sequences, events and macros (pass one as object to get its DDL).",
            json!({
                "type": "object",
                "properties": {
                    "object": { "type": "string", "description": "Optional table/view/routine name to inspect" }
                },
                "additionalProperties": false
            }),
            true,
            false,
            ann,
        ),
        tool_def(
            "query",
            "Run a read-only query against the active database (SQL for tabular engines, MongoDB MQL `db.<collection>.<op>(...)` for MongoDB, or Redis CLI read commands for Redis, Valkey, KeyDB and Dragonfly).",
            json!({
                "type": "object",
                "properties": {
                    "sql": { "type": "string", "description": "Read-only SQL, MongoDB MQL, or Redis CLI query" },
                    "limit": { "type": "integer", "minimum": 1, "description": "Max rows to return (default 1000)" },
                    "open_tab": { "type": "boolean", "description": "Also open the result in a tab in Manta" }
                },
                "required": ["sql"],
                "additionalProperties": false
            }),
            true,
            false,
            ann,
        ),
        tool_def(
            "mutate",
            "Submit a write/DDL statement (SQL, MongoDB MQL, or Redis CLI command) through Manta's access policy and Approvals drawer.",
            json!({
                "type": "object",
                "properties": {
                    "statement": { "type": "string", "description": "Write/DDL statement (SQL, MongoDB MQL, or Redis CLI command)" },
                    "reason": { "type": "string", "description": "Reason shown to the human reviewer" },
                    "preview": { "type": "string", "description": "Optional read-only preview query (SQL SELECT, MongoDB find, or Redis GET/TTL)" },
                    "wait_secs": { "type": "integer", "minimum": 1, "maximum": 60, "description": "Seconds to wait for approval (default 30)" }
                },
                "required": ["statement", "reason"],
                "additionalProperties": false
            }),
            false,
            true,
            ann,
        ),
        tool_def(
            "wait_approval",
            "Continue waiting for a pending or executing approval submitted by mutate.",
            json!({
                "type": "object",
                "properties": {
                    "approval_id": { "type": "string", "description": "Approval id returned by mutate" },
                    "wait_secs": { "type": "integer", "minimum": 1, "maximum": 60, "description": "Seconds to wait (default 30)" }
                },
                "required": ["approval_id"],
                "additionalProperties": false
            }),
            false,
            false,
            ann,
        ),
        tool_def(
            "open_object",
            "Open a table or view tab in Manta.",
            json!({
                "type": "object",
                "properties": {
                    "object": { "type": "string", "description": "Table or view name to open" }
                },
                "required": ["object"],
                "additionalProperties": false
            }),
            true,
            false,
            ann,
        ),
    ];
    if cross {
        for t in &mut tools {
            if matches!(
                t["name"].as_str(),
                Some("get_schema" | "query" | "mutate" | "open_object")
            ) {
                let props = &mut t["inputSchema"]["properties"];
                props["connection"] = json!({ "type": "string", "description": "Connection id or name; defaults to this tab's connection. See list_connections." });
                props["database"] = json!({ "type": "string", "description": "Database on that connection; defaults to the connection's default." });
            }
        }
        tools.push(list_connections_tool(ann));
        tools.push(list_databases_tool(ann));
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_socket_path_supports_windows_appdata_and_unix_xdg() {
        let mut win_env = HashMap::new();
        win_env.insert(
            "APPDATA".into(),
            r"C:\Users\Alice\AppData\Roaming".into(),
        );
        let win_pipe = default_socket_path_for_os(&win_env, true).expect("windows pipe");
        assert!(win_pipe.starts_with(r"\\.\pipe\manta-bridge-"), "{win_pipe}");

        let mut unix_env = HashMap::new();
        unix_env.insert("XDG_RUNTIME_DIR".into(), "/run/user/1000".into());
        let unix_sock = default_socket_path_for_os(&unix_env, false).expect("unix sock");
        let expected = PathBuf::from("/run/user/1000").join("manta").join("bridge.sock");
        assert_eq!(unix_sock, expected.to_string_lossy());
    }
}
