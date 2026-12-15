# Agent bridge, `manta` CLI and MCP server

The bridge (`manta-bridge`) is the in-app local IPC server. It is the only component that touches drivers on behalf of agents. The `manta` CLI (`manta-cli`) is a thin, blocking client that agents run from their shell. `manta mcp` is the same binary acting as a stdio JSON-RPC MCP server that forwards tool calls to the bridge.

The bridge accepts two kinds of token:
- **worktree session tokens**: one per in-app agent tab, bound to a single `(connection, database)`. With the global cross-connection switch on (`StatusPayload.cross_connection`), the token may also target other open, allowed connections (see Invariants).
- **the workspace MCP token**: one per app install, for external MCP clients; may target any connection the user has not excluded.

## Key files

- `crates/manta-bridge/src/lib.rs` — `BridgeServer`, `BridgeHandle`, `BridgeConfig`, `SessionScope`, `MCP_WORKSPACE_SESSION_ID`, shared state `Shared`.
- `crates/manta-bridge/src/auth.rs` — `generate_token`, `constant_time_eq`, `SessionTokenStore`, `WorkspaceCatalogStore`.
- `crates/manta-bridge/src/router.rs` — `handle`, `dispatch`, `mutate`, `execute_when_approved`, `map_error`, scope resolution and re-verification.
- `crates/manta-bridge/src/transport.rs` — Unix socket / Windows named-pipe `serve`, client `connect`, `handle_connection` (NDJSON loop).
- `crates/manta-core/src/ipc.rs` — all wire types.
- `crates/manta-cli/src/main.rs` — calls `manta_cli::run(std::env::args(), env, stdout, stderr)`.
- `crates/manta-cli/src/lib.rs` — command parsing (`imp::execute`), exit codes (`outcome_exit`), `agent-status` and `claude-statusline` hook commands.
- `crates/manta-cli/src/client.rs` — `call`, `call_with_client`, `call_with_timeout`. Blocking std IO, one request per connection.
- `crates/manta-cli/src/mcp.rs` — `serve_mcp`, `parse_mcp_args`, `default_socket_path`, tool and resource definitions.
- `crates/manta-cli/src/format.rs` — human output (`status`, `schema`, `table`).
- `crates/manta-app/src/mcp.rs` — `McpSettings`, `mcp_token_path`, `load_or_create_mcp_token`, `regenerate_mcp_token`, `workspace_connection_info`, `client_snippet_for_shell`, `McpClientPreset`.
- `crates/manta-app/src/agent.rs` — `launch_agent` (issues the token, builds the spec).
- `crates/manta-app/src/main.rs` — `start_bridge`, `bridge_socket_path`, `hand_launch_to_running_app`, seeding the workspace catalog.

## Core types & functions

- `SessionScope` — connection id/name, engine, env tag, database, access mode, `agent_session_id`, `agent_name`, `agent_query_timeout_secs` (0 = no limit).
- `BridgeConfig::new(socket_path)` — `default_wait` 90 s, `max_wait` 600 s.
- `BridgeHandle::issue_token(scope) -> String` — 64-hex, 256-bit token from `OsRng`.
- `BridgeHandle::revoke_token(token)` — removes the scope and calls `ApprovalManager::close_session(agent_session_id)`.
- `BridgeHandle::update_connection(id, name, env_tag, access_mode, timeout)` — rewrites live scopes and the workspace catalog after a connection edit.
- `BridgeHandle::set_mcp_config(enabled, token, disabled_ids)`, `set_workspace_connections`, `remove_workspace_connection` — maintain the workspace MCP catalog.
- `BridgeHandle::set_agent_cross_connection(on)` — live switch (off by default) for in-app agents targeting other connections. `set_mcp_config` exclusions also apply to in-app agents, so the app pushes them even when MCP is off.
- `BridgeHandle::revoke_mcp_session()`, `reject_mcp_connection(id, note)` — clean up external MCP approvals.
- `BridgeHandle::shutdown()` — stops accepting and removes the socket file (Unix).
- `WorkspaceCatalogStore::resolve_connection(token, selector)` — match order: exact id, then a unique exact name, then a unique case-insensitive name. Matches only enabled connections.
- `WorkspaceCatalogStore::resolve_live_connection(token, id)` — re-checks auth and enablement after an await.
- `router::AuthContext::{Worktree(SessionScope), Workspace { client_name }}`.
- `router::clamp_wait` — `wait_secs` clamped to `[1 s, max_wait]`, default `default_wait`.
- `router::with_agent_timeout` — wraps reads and previews. On timeout it fails with `MantaError::QueryTimedOut` and drops the future, which cancels the query.
- `manta_cli::run(args, env, out, err) -> i32` — test-friendly entry; env is passed as a `HashMap`.
- `manta_cli::mcp::McpConfig { socket, token, default_wait_secs }`, `serve_mcp(reader, writer, cfg)`.

## How it works

### Bridge

1. `main.rs::start_bridge` creates the socket dir (`0700`) and calls `BridgeServer::start(BridgeConfig::new(path), Arc<ConnectionManager>, approvals)`.
2. Unix `serve`:
   - A live socket at the path makes it return `"bridge already running"`. A stale socket is removed.
   - It binds the socket and sets mode `0600`.
3. Windows `serve`:
   - It creates `\\.\pipe\manta-bridge-<hash>` with an owner+SYSTEM-only DACL, `reject_remote_clients(true)` and `first_pipe_instance(true)`.
   - `PermissionDenied` means another instance owns the pipe, so it returns `"bridge already running"`.
4. `handle_connection` reads one request per line and writes one response per line. A connection may pipeline several requests. A client EOF while a request runs drops the request future: the approval waiter guard is released, but the approval itself is not cancelled.
5. `router::handle`:
   - Answers `Launch`, which sends `UiEvent::Launch`.
   - Otherwise authenticates and dispatches. Errors map to codes via `map_error`: `auth`, `query_rejected`, `query_timeout`, `session_switch_blocked`, `read_only_blocked`, `ssh_host_key_unknown`, `ssh_host_key_mismatch`, `approval_not_found`, `bad_request`, `driver`.
6. Method availability:
   - `Status`: worktree tokens only.
   - `ListConnections` and `ListDatabases`: workspace tokens, and worktree tokens while the cross-connection switch is on.
   - `AgentStatus`: worktree tokens only. It sends `UiEvent::AgentStatus`.
   - `Capabilities`: returns `BridgeCapabilities::Worktree(StatusPayload)` or `BridgeCapabilities::Workspace { connections }`.
   - `Schema`: returns `SchemaResponse { summary, routines }`. On "object not found" it adds `did you mean` suggestions (`close_names`, Levenshtein).
   - `Query`: default limit `DEFAULT_QUERY_LIMIT` = 1000.
   - `Mutate`: preview limit `PREVIEW_LIMIT` = 50.
   - `Wait`: only for approvals owned by the caller's `agent_session_id`. Other sessions' ids get the same `approval_not_found` body.

### CLI (`manta`)

- Commands: `status`, `schema [object]`, `query <sql> [--limit N] [--open-tab]`, `mutate <stmt> --reason <why> [--preview <read query>]`, `wait <approval-id>`, `open <object>`, `connections`, `databases <connection>`, `mcp [--socket P] [--token T]`. All accept `--json`. `connections`/`databases` and the `--connection`/`--database` flags (on `schema`, `query`, `mutate`, `open`) work for worktree tokens only while the cross-connection switch is on.
- Hidden hook commands: `agent-status <working|needs-you|idle> [--then argv...]` and `claude-statusline --cache <path>`.
- Env: `MANTA_SOCKET`, `MANTA_TOKEN`, `MANTA_WAIT_SECS` (whole seconds, forwarded as `wait_secs`).
- Exactly one positional argument is allowed. A second one errors with "quote the whole statement as one argument".
- Exit codes (`outcome_exit`):
  - 0 executed
  - 1 error, blocked or failed
  - 2 rejected
  - 3 still pending or executing (prints `manta wait <id>`; this goes to stderr when `--json` is set)
  - 4 expired or cancelled
- `error_message` appends a `hint:` for SSH host-key errors.
- `agent-status` sends the status with a 1 s timeout (`call_with_timeout`) and always exits 0. It then runs the `--then` argv, which is how Codex `notify` chaining works. The provider session id is taken from Codex's JSON payload, the last argv element, via `codex_thread_id`.
- `claude-statusline` reads Claude's statusLine JSON on stdin, writes the rate-limit cache file and prints `Manta · 5h N% · wk M%`.

### MCP server (`manta mcp`)

1. `parse_mcp_args` resolves the socket, token and default wait:
   - Socket: `--socket`, then `MANTA_SOCKET`, then `default_socket_path(env)`.
   - Token: `--token`, then `MANTA_TOKEN`.
   - Default wait: `MANTA_WAIT_SECS` clamped to 1..=60 (default 30).
2. `serve_mcp` reads newline-delimited JSON-RPC 2.0 from stdin.
   - It writes only JSON-RPC to stdout.
   - `initialize` is handled inline. It negotiates `2025-03-26` if requested, else `2024-11-05`, and stores `clientInfo.name`.
   - Every other request runs on its own thread, so a long `mutate` never blocks `ping`.
   - Notifications (no `id`) get no response. `id: null` is rejected.
3. `tools/list` calls `Capabilities`:
   - Worktree tokens get `worktree_tools`: `status`, `get_schema`, `query`, `mutate`, `wait_approval`, `open_object`. When capabilities report `cross_connection`, these gain optional `connection`/`database` params and the list adds `list_connections` and `list_databases`.
   - Anything else gets `workspace_tools`: `list_connections`, `list_databases`, `get_schema`, `query`, `mutate`, `wait_approval`, `open_object`. These take `connection`/`database` args.
   - `readOnlyHint`/`destructiveHint` annotations are emitted only for protocol `2025-03-26`.
4. Resources:
   - `manta://status`, `manta://schema`, `manta://connections`.
   - Template `manta://connection/{connection}/{database}/schema`. Segments are percent-encoded via `percent_encode_segment`.
5. `client_name` is forwarded in `BridgeRequest.client_name`. The bridge sanitizes it (`sanitize_client_name`: control chars stripped, max 64 chars, default `"MCP Client"`) and shows it as the approval card's agent name.

### App wiring per agent launch

1. `launch_agent` (`manta-app/src/agent.rs`) calls `bridge.issue_token(SessionScope { ... })` with a fresh UUID `agent_session_id` per tab.
2. `AgentLaunchContext` gets `socket_path`, `token` and `cli_bin_dir`. `cli_bin_dir` is the directory of the app executable; the `manta` binary must sit next to the app.
3. `SessionBundle::prepare` writes `<data_dir>/sessions/<id>/mcp.json`, holding `MANTA_SOCKET` (resolved endpoint) and `MANTA_TOKEN`, but only if `manta[.exe]` exists in `cli_bin_dir`.
4. Per-agent MCP injection:
   - Claude: `--mcp-config`.
   - Codex: `-c mcp_servers.manta.*`.
   - OpenCode: `OPENCODE_CONFIG_CONTENT`.
   - Everyone gets `MANTA_MCP_CONFIG` in env.
5. On build error, `launch_agent` revokes the token and deletes the partial session dir.
6. On agent exit, `Shell::agent_exited` revokes the token and deletes the bundle. Closing the tab does the same.
7. On a connection edit, `Shell` calls `bridge.update_connection(...)`, so live scopes pick up the new access mode or timeout.
8. Workspace MCP:
   - At startup `main.rs` seeds `set_workspace_connections` (from `ConnectionStore::list`), then always calls `set_mcp_config(token.is_some(), token, disabled_set)`, where `token` is `load_or_create_mcp_token(..)` only if `ui.json` has `mcp.enabled` (else `None`, so exclusions still bind in-app agents), and then `set_agent_cross_connection(mcp.agent_cross_connection)`.
   - Settings actions: disabling MCP or regenerating the token calls `revoke_mcp_session`. Excluding a connection calls `reject_mcp_connection`. Deleting a connection calls `remove_workspace_connection` before the async delete.

## Persistence & config

- Socket path: see `architecture.md`. Windows `%APPDATA%\manta\run\bridge.sock` maps to a pipe name.
- Workspace MCP token:
  - Stored at `<data_dir>/mcp_token`: 64 hex chars, written atomically (temp file + rename), mode `0600`, in a `0700` dir.
  - Never stored in `ui.json`. An invalid file content gets regenerated.
- `McpSettings { enabled, disabled_connections, agent_cross_connection }` lives in `ui.json`.
- External client snippets (`client_snippet_for_shell`) pass `MANTA_TOKEN` via env, never via argv. They set no `MANTA_SOCKET`, so `manta mcp` falls back to `default_socket_path`.
- Session tokens are in-memory only. They do not survive an app restart; restored agent tabs get new tokens.

## Invariants & gotchas

- Token comparison for the workspace token uses `constant_time_eq`. Session tokens are HashMap lookups.
- With the cross-connection switch off, a worktree token cannot override `connection`/`database`: either returns `bad_request` (`worktree-scoped token cannot override connection or database`).
- With the switch on, an excluded or unknown target returns `bad_request` (`connection "<needle>" not found or not allowed for agents`). Only an allowed target that is not currently connected (`ConnectionManager::is_connected`) gets `bad_request` (`connection "<name>" is not open in Manta; ask the user to open it first`). The bridge never creates a driver for a non-connected cross target.
- Selector resolution for worktree tokens (`resolve_agent_target`): (1) the tab's connection id selects the tab; (2) an exact name is counted across the tab's own connection and the allowed (non-excluded) connections, deduped by id: more than one match is `bad_request` (`multiple enabled connections are named "<needle>"; specify the connection id instead`), a single match on the tab selects the tab; (3) otherwise `resolve_for_agent` (exact name, then case-insensitive), where a result equal to the tab's id selects the tab; (4) if that finds nothing, a case-insensitive match on the tab's own name selects the tab. Excluded connections never count toward ambiguity.
- The tab's own connection is always allowed (even if excluded or not yet connected) and keeps on-demand connect. Each target keeps its own access mode, env tag and query timeout. The workspace MCP token is never given to agents.
- `ScopeKind { Tab, AgentCross, Workspace }` (router.rs) replaced `is_workspace: bool`. `AgentCross` scopes keep the tab's `agent_session_id`/`agent_name` but are re-resolved live like workspace scopes. Switching the setting off (or excluding the target) mid-flight makes the pending mutate refuse at re-verify/execution with `bad_request` without closing the tab's approval session. A `Tab` scope whose database differs from the token's (an own-connection `database` override) is re-checked the same way: once the switch is off, re-verify fails and an approved write is refused (`Failed`).
- Workspace MCP sessions all share `agent_session_id = "mcp-workspace"` (`MCP_WORKSPACE_SESSION_ID`). Any external client holding the token can `wait` on another external client's approval.
- Disabled connections are filtered out before name matching, so their existence never leaks through ambiguity errors.
- Auto-approved and approved writes run in detached tasks. A client disconnect must not cancel a write mid-flight or skip its audit line.
- In `execute_when_approved`, a stopped in-app agent's write still runs under its submit-time scope; only workspace scopes are re-resolved live. If the record was forgotten (session closed), the audit outcome gets the suffix `(session closed)`.
- The `BridgeError` doc comment in `ipc.rs` does not list `query_timeout`, but `map_error` emits it.
- `call_with_timeout` has no timeout on Windows named pipes (a `shortcut:` comment in `client.rs`).
- Do not print diagnostics to stdout in `mcp.rs`; it breaks the MCP framing.
- `PtySession::spawn` strips every inherited `MANTA_*` variable before applying `spec.env`, so a token from the app's own env never leaks.

## Tests

- `crates/manta-bridge/tests/bridge_integration.rs` — fake `DriverProvider`s (`Provider`, `HostKeyProvider`, `GatedProvider`). Covers auth, scopes, approvals, revocation races and the workspace catalog. Unix-gated. Run: `cargo test -p manta-bridge`.
- `crates/manta-cli/tests/cli_e2e.rs`, `crates/manta-cli/tests/mcp_e2e.rs` — start a real bridge with a fake provider and drive `manta_cli::run` / `serve_mcp`. Run: `cargo test -p manta-cli`.
- Inline tests: `ipc.rs` (serde compatibility, pipe naming), `manta-cli/src/lib.rs` (agent-status, statusline, hints), `manta-cli/src/mcp.rs` (`default_socket_path_*`), `manta-app/src/mcp.rs` (token file mode, snippets never put the token on argv).
- `crates/manta-e2e/tests/sqlite_agent_flow.rs` — full flow on SQLite: `cargo test -p manta-e2e`.
- `crates/manta-app/tests/bridge_ui_wiring.rs`, `agent_launch.rs` — app-side wiring.

## Common changes

- **New CLI command:**
  1. Add it to `USAGE` and the `max_positional`/`method` match in `imp::execute` (`manta-cli/src/lib.rs`).
  2. Add human output in `format.rs`.
  3. Add a `BridgeMethod` variant and router support if it needs new bridge behavior.
  4. Update `skill::MANTA_SKILL_MD` so agents learn it.
  5. Add tests in `cli_e2e.rs`.
- **New MCP tool:**
  1. Add a `tool_def` to `worktree_tools` and/or `workspace_tools` with the right read-only/destructive hints.
  2. Map it in `handle_tool_call`.
  3. Add a test in `mcp_e2e.rs`.
- **New external MCP client preset:**
  1. Add a variant to `McpClientPreset` and `ALL` (update the array length).
  2. Fill in `label`, `hint` and a branch in `client_snippet_for_shell`.
  3. Keep the token in env.
- **New scope field:**
  1. Add it to `SessionScope`, `WorkspaceConnectionInfo` (`#[serde(default)]`) and `scope_from_workspace`.
  2. Add it to `update_connection` in both stores, to `workspace_connection_info`, and to `launch_agent`.
