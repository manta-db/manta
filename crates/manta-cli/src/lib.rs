//! `manta` CLI: the only door through which agents reach the database.
//!
//! Talks NDJSON over the local bridge endpoint named by `MANTA_SOCKET` (Unix domain socket on
//! Linux/macOS, Named Pipe on Windows), authenticating with `MANTA_TOKEN`.

mod client;
mod format;
pub mod mcp;

use std::collections::HashMap;
use std::io::Write;

/// Runs the CLI and returns the process exit code.
///
/// `args` is the full argv **including** `argv[0]` (as from `std::env::args()`).
/// Exit codes: 0 ok/executed, 1 error/blocked/failed, 2 rejected, 3 still pending
/// (prints `manta wait <id>`), 4 expired/cancelled.
pub fn run(
    args: Vec<String>,
    env: &HashMap<String, String>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    imp::run(args, env, out, err)
}

pub(crate) use imp::error_message;

mod imp {
    use std::collections::HashMap;
    use std::io::Write;

    use manta_core::approval::ApprovalState;
    use manta_core::driver::{QueryResult, SchemaResponse};
    use manta_core::ipc::{BridgeMethod, MutateOutcome, StatusPayload, WorkspaceConnectionInfo};
    use serde_json::Value;

    use crate::{client, format};

    const USAGE: &str = "usage: manta <command> [options]\n\
        \n\
        commands:\n\
        \x20 status\n\
        \x20 schema [object]\n\
        \x20 query <sql> [--limit N] [--open-tab]\n\
        \x20 mutate <statement> --reason <why> [--preview <read query>]\n\
        \x20 wait <approval-id>\n\
        \x20 open <object>\n\
        \x20 connections\n\
        \x20 databases <connection>\n\
        \x20 mcp [--socket <path>] [--token <token>]\n\
        \n\
        schema/query/mutate/open also accept --connection <id|name> and --database <name>\n\
        when Manta allows agents to reach other open connections.\n\
        \n\
        All commands accept --json. Env: MANTA_SOCKET, MANTA_TOKEN, MANTA_WAIT_SECS.\n";

    #[derive(Default)]
    struct Opts {
        positional: Vec<String>,
        json: bool,
        open_tab: bool,
        limit: Option<usize>,
        reason: Option<String>,
        preview: Option<String>,
        connection: Option<String>,
        database: Option<String>,
    }

    fn parse_opts(rest: &[String]) -> Result<Opts, String> {
        let mut o = Opts::default();
        let mut it = rest.iter();
        while let Some(a) = it.next() {
            let mut value = |name: &str| {
                it.next()
                    .cloned()
                    .ok_or_else(|| format!("{name} requires a value"))
            };
            match a.as_str() {
                "--json" => o.json = true,
                "--open-tab" => o.open_tab = true,
                "--limit" => {
                    let v = value("--limit")?;
                    o.limit = Some(
                        v.parse()
                            .map_err(|_| format!("invalid --limit value: {v}"))?,
                    );
                }
                "--reason" => o.reason = Some(value("--reason")?),
                "--preview" => o.preview = Some(value("--preview")?),
                "--connection" => o.connection = Some(value("--connection")?),
                "--database" => o.database = Some(value("--database")?),
                s if s.starts_with("--") => return Err(format!("unknown option: {s}")),
                _ => o.positional.push(a.clone()),
            }
        }
        Ok(o)
    }

    fn wait_secs(env: &HashMap<String, String>) -> Result<Option<u64>, String> {
        match env.get("MANTA_WAIT_SECS") {
            None => Ok(None),
            Some(v) => v
                .trim()
                .parse()
                .map(Some)
                .map_err(|_| format!("invalid MANTA_WAIT_SECS: {v:?} (expected whole seconds)")),
        }
    }

    pub fn run(
        args: Vec<String>,
        env: &HashMap<String, String>,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> i32 {
        match execute(&args, env, out, err) {
            Ok(code) => code,
            Err(msg) => {
                let _ = writeln!(err, "manta: {msg}");
                1
            }
        }
    }

    fn execute(
        args: &[String],
        env: &HashMap<String, String>,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<i32, String> {
        let Some(cmd) = args.get(1) else {
            let _ = write!(err, "{USAGE}");
            return Ok(1);
        };
        if matches!(cmd.as_str(), "-h" | "--help" | "help") {
            let _ = write!(out, "{USAGE}");
            return Ok(0);
        }
        if cmd == "mcp" {
            let cfg = crate::mcp::parse_mcp_args(&args[2..], env)?;
            let stdin = std::io::stdin();
            crate::mcp::serve_mcp(stdin.lock(), std::io::stdout(), cfg)?;
            return Ok(0);
        }
        if cmd == "claude-statusline" {
            return run_claude_statusline(&args[2..], out);
        }
        if cmd == "agent-status" {
            return Ok(run_agent_status(&args[2..], env, out, err));
        }
        let opts = parse_opts(&args[2..])?;
        let max_positional = match cmd.as_str() {
            "status" | "connections" => 0,
            "schema" | "databases" | "query" | "mutate" | "wait" | "open" => 1,
            _ => usize::MAX,
        };
        if let Some(extra) = opts.positional.get(max_positional) {
            return Err(format!(
                "{cmd}: unexpected argument {extra:?} (quote the whole statement as one argument)\n{USAGE}"
            ));
        }
        let arg = |n: usize, what: &str| {
            opts.positional
                .get(n)
                .cloned()
                .ok_or_else(|| format!("{cmd}: missing <{what}>\n{USAGE}"))
        };
        let method = match cmd.as_str() {
            "status" => BridgeMethod::Status,
            "connections" => BridgeMethod::ListConnections,
            "databases" => BridgeMethod::ListDatabases {
                connection: arg(0, "connection")?,
            },
            "schema" => BridgeMethod::Schema {
                object: opts.positional.first().cloned(),
                connection: opts.connection.clone(),
                database: opts.database.clone(),
            },
            "query" => BridgeMethod::Query {
                query: arg(0, "sql")?,
                limit: opts.limit,
                open_tab: opts.open_tab,
                connection: opts.connection.clone(),
                database: opts.database.clone(),
            },
            "mutate" => BridgeMethod::Mutate {
                statement: arg(0, "statement")?,
                reason: opts.reason.clone().ok_or("mutate: --reason is required")?,
                preview: opts.preview.clone(),
                wait_secs: wait_secs(env)?,
                connection: opts.connection.clone(),
                database: opts.database.clone(),
            },
            "wait" => BridgeMethod::Wait {
                approval_id: arg(0, "approval-id")?,
                wait_secs: wait_secs(env)?,
            },
            "open" => BridgeMethod::Open {
                target: arg(0, "object")?,
                connection: opts.connection.clone(),
                database: opts.database.clone(),
            },
            other => return Err(format!("unknown command: {other}\n{USAGE}")),
        };
        let socket = env.get("MANTA_SOCKET").ok_or("MANTA_SOCKET is not set")?;
        let token = env.get("MANTA_TOKEN").ok_or("MANTA_TOKEN is not set")?;

        let resp = client::call(socket, token, method)?;
        if !resp.ok {
            let e = resp
                .error
                .ok_or("bridge returned ok:false without an error")?;
            return Err(error_message(&e.code, e.message));
        }
        let data = resp.data.unwrap_or(Value::Null);
        if opts.json {
            writeln!(out, "{data}").map_err(|e| e.to_string())?;
        }
        match cmd.as_str() {
            "status" => human(opts.json, out, &data, |s: StatusPayload| format::status(&s))?,
            "schema" => human(opts.json, out, &data, |s: SchemaResponse| format::schema(&s))?,
            "query" => human(opts.json, out, &data, |r: QueryResult| format::table(&r))?,
            "connections" => human(opts.json, out, &data, |c: Vec<WorkspaceConnectionInfo>| {
                c.iter()
                    .map(|c| format!("{}\t{:?}\t{}\n", c.name, c.engine, c.id))
                    .collect::<String>()
            })?,
            "databases" => human(opts.json, out, &data, |d: Vec<String>| {
                d.iter().map(|n| format!("{n}\n")).collect::<String>()
            })?,
            "mutate" | "wait" => {
                let outcome: MutateOutcome = serde_json::from_value(data)
                    .map_err(|e| format!("unexpected response: {e}"))?;
                return outcome_exit(&outcome, opts.json, out, err);
            }
            _ => {}
        }
        Ok(0)
    }

    /// The bridge's error message, plus what to do about it when the agent cannot fix it alone.
    pub(crate) fn error_message(code: &str, message: String) -> String {
        let hint = match code {
            "ssh_host_key_unknown" => "open Manta and trust the host key for this connection",
            "ssh_host_key_mismatch" => {
                "the server's host key does not match the recorded one — verify it with your administrator"
            }
            _ => return message,
        };
        format!("{message}\nhint: {hint}")
    }

    fn human<T: serde::de::DeserializeOwned>(
        json: bool,
        out: &mut dyn Write,
        data: &Value,
        render: impl FnOnce(T) -> String,
    ) -> Result<(), String> {
        if json {
            return Ok(());
        }
        let v: T = serde_json::from_value(data.clone())
            .map_err(|e| format!("unexpected response: {e}"))?;
        write!(out, "{}", render(v)).map_err(|e| e.to_string())
    }

    fn outcome_exit(
        o: &MutateOutcome,
        json: bool,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<i32, String> {
        let id = o.approval_id.as_deref().unwrap_or("");
        let (code, stdout_msg, stderr_msg) = match &o.state {
            ApprovalState::Executed { result } => (
                0,
                Some(format!("executed ({} rows affected)", result.rows_affected)),
                None,
            ),
            ApprovalState::Failed { error } => {
                (1, None, Some(format!("execution failed: {error}")))
            }
            ApprovalState::Rejected { note } => (
                2,
                None,
                Some(match note {
                    Some(n) => format!("rejected by reviewer: {n}"),
                    None => "rejected by reviewer".to_string(),
                }),
            ),
            ApprovalState::Pending | ApprovalState::Executing { .. } => (
                3,
                Some(format!(
                    "still waiting for human approval; run: manta wait {id}"
                )),
                None,
            ),
            ApprovalState::Expired => (4, None, Some("approval expired".to_string())),
            ApprovalState::Cancelled => (4, None, Some("approval cancelled".to_string())),
        };
        // With --json stdout carries only the JSON document; the wait hint then goes to stderr.
        if let Some(m) = stdout_msg {
            if !json {
                writeln!(out, "{m}").map_err(|e| e.to_string())?;
            } else if code == 3 {
                writeln!(err, "{m}").map_err(|e| e.to_string())?;
            }
        }
        if let Some(m) = stderr_msg {
            writeln!(err, "manta: {m}").map_err(|e| e.to_string())?;
        }
        Ok(code)
    }

    /// Codex appends its JSON payload as the last argv element; Antigravity (`--stdin-json`)
    /// passes its hook JSON payload (with `conversationId`) on stdin.
    fn agent_status_method(rest: &[String], stdin_json: Option<&str>) -> Option<BridgeMethod> {
        let status_arg = match rest.iter().position(|a| a == "--then") {
            Some(i) => &rest[..i],
            None => rest,
        };
        let status = status_arg.first().and_then(|w| {
            serde_json::from_value::<manta_core::ipc::ReportedStatus>(Value::String(w.clone())).ok()
        })?;
        let provider_session_id = stdin_json
            .and_then(manta_core::agent_resume::antigravity_conversation_id)
            .or_else(|| {
                rest.last()
                    .and_then(|p| manta_core::agent_resume::codex_thread_id(p))
            });
        Some(BridgeMethod::AgentStatus {
            status,
            provider_session_id,
        })
    }

    fn has_stdin_json_flag(rest: &[String]) -> bool {
        let status_arg = match rest.iter().position(|a| a == "--then") {
            Some(i) => &rest[..i],
            None => rest,
        };
        status_arg.iter().any(|a| a == "--stdin-json")
    }

    /// Hook entry point: reports status, optionally runs `--then <argv>...`, always exits 0.
    fn run_agent_status(
        rest: &[String],
        env: &HashMap<String, String>,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> i32 {
        let then = match rest.iter().position(|a| a == "--then") {
            Some(i) => &rest[i + 1..],
            None => &rest[..0],
        };
        let stdin_mode = has_stdin_json_flag(rest);
        let stdin_buf = if stdin_mode {
            let mut buf = String::new();
            let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf);
            Some(buf)
        } else {
            None
        };
        let method = agent_status_method(rest, stdin_buf.as_deref());
        match (method, env.get("MANTA_SOCKET"), env.get("MANTA_TOKEN")) {
            (None, ..) => {
                let _ = writeln!(
                    err,
                    "usage: manta agent-status <working|needs-you|idle> [--stdin-json] [--then <argv>...]"
                );
            }
            (Some(method), Some(socket), Some(token)) => {
                let r = client::call_with_timeout(
                    socket,
                    token,
                    std::time::Duration::from_secs(1),
                    method,
                );
                let failure = match r {
                    Ok(resp) if !resp.ok => resp.error.map(|e| e.message),
                    Ok(_) => None,
                    Err(e) => Some(e),
                };
                if let Some(e) = failure {
                    let _ = writeln!(err, "manta agent-status: {e}");
                }
            }
            _ => {
                let _ = writeln!(err, "manta agent-status: MANTA_SOCKET/MANTA_TOKEN not set");
            }
        }
        if stdin_mode {
            // Antigravity hooks strictly parse stdout as protojson; emit an empty JSON object.
            let _ = writeln!(out, "{{}}");
        }
        if let Some((prog, args)) = then.split_first()
            && let Err(e) = std::process::Command::new(prog).args(args).status()
        {
            let _ = writeln!(err, "manta agent-status: cannot run {prog}: {e}");
        }
        0
    }

    fn run_claude_statusline(rest: &[String], out: &mut dyn Write) -> Result<i32, String> {
        let mut cache_path: Option<std::path::PathBuf> = None;
        let mut it = rest.iter();
        while let Some(arg) = it.next() {
            if arg == "--cache"
                && let Some(p) = it.next()
            {
                cache_path = Some(std::path::PathBuf::from(p));
            }
        }
        let mut buf = String::new();
        let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf);
        format_and_cache_claude_statusline(&buf, cache_path.as_deref(), out)
    }

    fn format_and_cache_claude_statusline(
        stdin_json: &str,
        cache_path: Option<&std::path::Path>,
        out: &mut dyn Write,
    ) -> Result<i32, String> {
        let now = manta_core::agent_usage::now_unix_secs();
        if let Some(parsed) =
            manta_core::agent_usage::parse_claude_statusline_payload(stdin_json, now)
        {
            if let Some(path) = cache_path {
                let _ = manta_core::agent_usage::write_claude_rate_limit_cache(path, &parsed);
            }
            let mut parts = Vec::new();
            if let Some(h5) = parsed.five_hour_used_percent {
                parts.push(format!("5h {h5}%"));
            }
            if let Some(d7) = parsed.seven_day_used_percent {
                parts.push(format!("wk {d7}%"));
            }
            if !parts.is_empty() {
                let _ = writeln!(out, "Manta · {}", parts.join(" · "));
            }
        }
        Ok(0)
    }

    #[cfg(test)]
    mod tests {
        use super::{agent_status_method, error_message, format_and_cache_claude_statusline};
        use manta_core::ipc::{BridgeMethod, ReportedStatus};

        #[test]
        fn agent_status_forwards_codex_thread_id() {
            let argv: Vec<String> = [
                "idle",
                "--then",
                "notify-send",
                r#"{"type":"agent-turn-complete","thread-id":"0199a213-81c0-7800-8aa1-bbab2a035a53"}"#,
            ]
            .map(String::from)
            .to_vec();
            assert_eq!(
                agent_status_method(&argv, None),
                Some(BridgeMethod::AgentStatus {
                    status: ReportedStatus::Idle,
                    provider_session_id: Some("0199a213-81c0-7800-8aa1-bbab2a035a53".into()),
                })
            );
            assert_eq!(
                agent_status_method(&["idle".to_string()], None),
                Some(BridgeMethod::AgentStatus {
                    status: ReportedStatus::Idle,
                    provider_session_id: None,
                })
            );
        }

        #[test]
        fn agent_status_forwards_antigravity_conversation_id_from_stdin() {
            let argv = vec!["working".to_string(), "--stdin-json".to_string()];
            let payload =
                r#"{"conversationId":"79ef2f3e-5af5-47a2-bd4e-8571cdb7bbd0","hookEventName":"PreInvocation"}"#;
            assert_eq!(
                agent_status_method(&argv, Some(payload)),
                Some(BridgeMethod::AgentStatus {
                    status: ReportedStatus::Working,
                    provider_session_id: Some("79ef2f3e-5af5-47a2-bd4e-8571cdb7bbd0".into()),
                })
            );
            assert_eq!(
                agent_status_method(&argv, Some(r#"{"conversationId":"not-a-uuid"}"#)),
                Some(BridgeMethod::AgentStatus {
                    status: ReportedStatus::Working,
                    provider_session_id: None,
                })
            );
        }

        #[test]
        fn claude_statusline_caches_rate_limits_and_formats_summary() {
            let dir = std::env::temp_dir().join(format!(
                "manta-cli-sl-{}",
                std::process::id()
            ));
            let cache = dir.join("system.json");
            let mut out = Vec::new();
            let payload = r#"{"rate_limits":{"five_hour":{"used_percentage":12,"resets_at":2000000000},"seven_day":{"used_percentage":60,"resets_at":2000200000}}}"#;
            let code =
                format_and_cache_claude_statusline(payload, Some(&cache), &mut out).unwrap();
            assert_eq!(code, 0);
            assert_eq!(String::from_utf8(out).unwrap().trim(), "Manta · 5h 12% · wk 60%");
            let saved = std::fs::read_to_string(&cache).unwrap();
            assert!(saved.contains("60"));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn ssh_host_key_errors_carry_a_hint() {
            assert_eq!(
                error_message("ssh_host_key_unknown", "unknown SSH host key".into()),
                "unknown SSH host key\nhint: open Manta and trust the host key for this connection"
            );
            assert_eq!(
                error_message("ssh_host_key_mismatch", "MISMATCH".into()),
                "MISMATCH\nhint: the server's host key does not match the recorded one — verify it \
                 with your administrator"
            );
            assert_eq!(error_message("driver", "boom".into()), "boom");
        }
    }
}
