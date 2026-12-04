//! `manta` CLI: the only door through which agents reach the database.
//!
//! Talks NDJSON over the Unix socket named by `MANTA_SOCKET`, authenticating with `MANTA_TOKEN`.

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod format;
#[cfg(unix)]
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
    #[cfg(unix)]
    {
        imp::run(args, env, out, err)
    }
    #[cfg(not(unix))]
    {
        let _ = (args, env, out);
        let _ = writeln!(err, "manta: unsupported platform (Unix sockets required)");
        1
    }
}

#[cfg(unix)]
pub(crate) use imp::error_message;

#[cfg(unix)]
mod imp {
    use std::collections::HashMap;
    use std::io::Write;

    use manta_core::approval::ApprovalState;
    use manta_core::driver::{QueryResult, SchemaResponse};
    use manta_core::ipc::{BridgeMethod, MutateOutcome, StatusPayload};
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
        \x20 mcp [--socket <path>] [--token <token>]\n\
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
        let opts = parse_opts(&args[2..])?;
        let max_positional = match cmd.as_str() {
            "status" => 0,
            "schema" | "query" | "mutate" | "wait" | "open" => 1,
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
            "schema" => BridgeMethod::Schema {
                object: opts.positional.first().cloned(),
                connection: None,
                database: None,
            },
            "query" => BridgeMethod::Query {
                query: arg(0, "sql")?,
                limit: opts.limit,
                open_tab: opts.open_tab,
                connection: None,
                database: None,
            },
            "mutate" => BridgeMethod::Mutate {
                statement: arg(0, "statement")?,
                reason: opts.reason.clone().ok_or("mutate: --reason is required")?,
                preview: opts.preview.clone(),
                wait_secs: wait_secs(env)?,
                connection: None,
                database: None,
            },
            "wait" => BridgeMethod::Wait {
                approval_id: arg(0, "approval-id")?,
                wait_secs: wait_secs(env)?,
            },
            "open" => BridgeMethod::Open {
                target: arg(0, "object")?,
                connection: None,
                database: None,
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

    #[cfg(test)]
    mod tests {
        use super::error_message;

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
