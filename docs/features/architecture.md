# Architecture

Manta is a native gpui desktop database workspace. Coding agents (Claude Code, Codex, ...) run inside the app's embedded terminals or as external MCP clients. They never get database credentials. Every agent DB operation goes through the `manta` CLI (or `manta mcp`). The CLI talks NDJSON over a local IPC endpoint to the in-app bridge. The bridge authenticates the token, classifies the statement, applies the connection's access policy, routes writes through human approval, and only then calls the driver. This doc covers the workspace layout and that request path. Details live in `agent-bridge-cli-mcp.md`, `approval-and-classifier.md` and `coding-agents.md`.

## Key files

- `Cargo.toml` — workspace with 7 members. Patches `xim-ctext`/`zed-xim` from `vendor/`. Dev profile uses `debug = "line-tables-only"`.
- `crates/manta-core/src/lib.rs` — domain types and contracts. Has no internal crate deps.
- `crates/manta-core/src/ipc.rs` — wire protocol (`BridgeRequest`, `BridgeMethod`, `BridgeResponse`) and `UiEvent`.
- `crates/manta-core/src/policy.rs` — `check_execution`, the single policy gate.
- `crates/manta-core/src/classifier/` — SQL/Mongo/Redis statement classification.
- `crates/manta-core/src/approval.rs` — `ApprovalManager` state machine.
- `crates/manta-core/src/driver.rs` — `DriverAdapter` and `DriverProvider` traits.
- `crates/manta-bridge/src/` — IPC server: `transport.rs`, `auth.rs`, `router.rs`, plus `BridgeHandle` in `lib.rs`.
- `crates/manta-cli/src/` — the `manta` binary: `lib.rs` (commands), `client.rs` (sync IPC client), `mcp.rs` (stdio MCP server), `format.rs`.
- `crates/manta-drivers/src/` — engine drivers, `ConnectionStore`, `ConnectionManager` (implements `DriverProvider`), SSH/TLS, keyring secrets.
- `crates/manta-terminal/src/` — PTY (`pty.rs`) plus a gpui `TerminalView` (`view.rs`) for agent tabs.
- `crates/manta-app/src/main.rs` — starts the tokio runtime, `ApprovalManager`, the bridge and the window. Also handles single-instance handoff.
- `crates/manta-app/src/lib.rs` — library half: GPUI-free models (`agent.rs`, `mcp.rs`, `agent_status.rs`, `state.rs`, ...), unit-testable.
- `crates/manta-app/src/views/`, `crates/manta-app/src/panes/mod.rs` — binary-side gpui views. `Shell` lives in `panes`.
- `crates/manta-e2e/tests/sqlite_agent_flow.rs` — end-to-end CLI -> bridge -> SQLite test.

## Crates and dependency direction

| Crate | Owns | Internal deps |
|---|---|---|
| `manta-core` | connection config, `EngineKind`/`AccessMode`/`EnvTag`/`WorktreeKey`, driver traits, IPC types, classifier, policy, approvals, agent launch/accounts/usage/resume, skill text | none |
| `manta-drivers` | Postgres/MySQL/MariaDB/SQLite/DuckDB/ClickHouse/MSSQL/Redis/MongoDB drivers (cargo features), `ConnectionStore`, `ConnectionManager`, SSH tunnels, TLS, keyring | core |
| `manta-bridge` | local IPC server, session/workspace tokens, request router | core |
| `manta-cli` | `manta` binary (lib name `manta_cli`), stdio MCP server | core only (does not link the bridge) |
| `manta-terminal` | `PtySession`, `TerminalView`, palette | core (for `AgentLaunchSpec`) |
| `manta-app` | gpui UI, launches agents, wires bridge events to UI | core, bridge, drivers, terminal |
| `manta-e2e` | test-only crate | dev-deps: core, bridge, cli, drivers (sqlite only) |

Direction: `app -> {bridge, drivers, terminal} -> core`, and `cli -> core`. The CLI and bridge share only `manta-core::ipc` types. Keep that file backward compatible (see Invariants).

## Core types & functions

- `manta_core::ipc::BridgeRequest { id, token, client_name, method }` — one NDJSON line. `method` is flattened as `{"method":..., "params":...}`.
- `manta_core::ipc::BridgeMethod` — `Capabilities | Status | ListConnections | ListDatabases | Schema | Query | Mutate | Wait | Open | AgentStatus | Launch`.
- `manta_core::ipc::BridgeResponse::{success, failure}` — one line per request, echoes `id`.
- `manta_core::ipc::resolve_bridge_endpoint` / `windows_pipe_name_for_path` — socket path to endpoint. On Windows this is `\\.\pipe\manta-bridge-<fnv64 hex>`.
- `manta_core::ipc::UiEvent` — bridge-to-UI events: `OpenObjectTab`, `OpenQueryResultTab`, `AuditLogged`, `AgentStatus`, `Launch`.
- `manta_core::driver::DriverProvider::driver(connection_id)` — how the bridge gets a driver. Implemented by `manta_drivers::manager::ConnectionManager`.
- `manta_core::policy::check_execution(engine, access, intent, input) -> PolicyDecision`.
- `manta_core::approval::ApprovalManager` — shared between the bridge (submit/wait/complete) and the UI (subscribe/decide).
- `manta_bridge::BridgeServer::start(config, drivers, approvals) -> (BridgeHandle, UnboundedReceiver<UiEvent>)`.

## How it works (request path)

1. **Launch.** `Shell::launch_agent` (`panes/mod.rs`) builds an `AgentLaunchRequest`. Then `manta_app::agent::launch_agent` calls `BridgeHandle::issue_token(SessionScope)`, and `AgentRegistry::build_builtin_launch` writes the session bundle and produces `AgentLaunchSpec`. The spec env carries `MANTA_SOCKET`, `MANTA_TOKEN` and a `PATH` with the CLI dir in front. `PtySession::spawn` runs it in a `TerminalView`.
2. **Agent call.** The agent runs `manta query "..."` (or calls the `manta` MCP server, which is `manta mcp`). `manta_cli::client::call` opens the endpoint: a Unix socket via `std::os::unix::net::UnixStream`, or the named pipe opened as a file on Windows. It writes one `BridgeRequest` line and reads one response line.
3. **Transport.** `manta_bridge::transport::serve` accepts connections. `handle_connection` reads lines, parses `BridgeRequest`, and calls `router::handle`. While a request is in flight it watches for client EOF and drops the request future on EOF.
4. **Auth.** `router::handle` answers `Launch` before auth. Otherwise it resolves `AuthContext::Worktree(SessionScope)` from `SessionTokenStore::lookup`, or `AuthContext::Workspace` from `WorkspaceCatalogStore::authenticate`. If neither matches it returns the `auth` error.
5. **Scope.** `resolve_target_scope` resolves the scope. A worktree token is fixed to one `(connection_id, database)`. A workspace token must name a connection; the database defaults to `default_database`, then to `EngineKind::implicit_default_database`.
6. **Policy.** `check_execution` runs the classifier (`QueryClassifier::classify`). `SessionSwitch` is always rejected. `Read` intent needs a read-only statement. `Mutate` intent needs a non-read statement and maps `AccessMode` to `ReadOnlyBlocked`, `AutoApprove` or `NeedsApproval`.
7. **Driver lookup and re-verify.** The router calls `shared.drivers.driver(id).await`. `reverify_live_scope` then re-reads the token or workspace config to close TOCTOU windows, and policy is checked again on the live scope.
8. **Read.** `driver.execute_read(db, query, limit)` runs under `with_agent_timeout`. With `--open-tab`, the router sends `UiEvent::OpenQueryResultTab`.
9. **Write.**
   - `AutoApprove`: the write runs in a detached `tokio::spawn`.
   - `NeedsApproval`: the router builds an `ApprovalRequest` (with an optional preview result) and calls `ApprovalManager::submit`. It spawns `execute_when_approved` and then calls `wait_until_terminal` for the clamped wait.
   - The UI card calls `ApprovalManager::decide`. The bridge task re-checks policy and calls `driver.execute_write`, then `ApprovalManager::complete`.
   - Each write emits `UiEvent::AuditLogged`.
10. **Response.** A `MutateOutcome { approval_id, state }` goes back to the CLI, which maps the state to an exit code.
11. **UI side.** `Shell` drains the `UiEvent` receiver (`panes/mod.rs`, `state.rs`). It also subscribes to `ApprovalManager::subscribe()` and calls `resync_approvals` to render cards.

## Persistence & config

- Bridge socket (`main.rs::bridge_socket_path`):
  - `$XDG_RUNTIME_DIR/manta/bridge.sock`, else `<dirs::data_dir()>/manta/run/bridge.sock`.
  - The directory is created `0700`. The socket is `chmod 0600`.
  - On Windows the path is hashed to a named pipe with an owner-only DACL (`OWNER_ONLY_SDDL`), `reject_remote_clients(true)` and `first_pipe_instance`.
- App data dir (`Services::data_dir`) = `<dirs::data_dir()>/manta`. It holds `sessions/`, `workspaces/`, `accounts/`, `agent-sessions/`, `usage_cache/` and `mcp_token`.
- UI prefs: `<dirs::config_dir()>/manta/ui.json` (`ui::prefs::default_ui_prefs_path`). Holds AI agent prefs, MCP settings, accounts.
- Tabs/layouts including agent `AgentSessionRecord`: `workspace.json` (`workspace_store.rs`).
- Approvals and tokens are in-memory only. Approval TTL is `APPROVAL_TTL` = 30 min (`main.rs`).

## Invariants & gotchas

- Only `manta-core` may define wire types. The CLI binary may be older or newer than the app, so new `BridgeMethod` params must be `#[serde(default)]`. See the `legacy_bridge_request_deserializes_without_new_optional_fields` test in `ipc.rs`.
- The CLI does not depend on `manta-bridge`. Do not add that dependency; the CLI uses blocking std IO on purpose.
- A second app instance detects `"bridge already running"` from `transport::serve`. It then sends `BridgeMethod::Launch` with its argv via `hand_launch_to_running_app` and exits. `Launch` needs no token because the endpoint is owner-only.
- `manta_cli::mcp::default_socket_path_for_os` mirrors `main.rs::socket_dir`/`bridge_socket_path`. External MCP snippets omit `MANTA_SOCKET`, so change both functions together.
- Policy is evaluated several times: before driver lookup, after it, after the preview, after submit, and right before an approved write. Do not remove the later checks; they handle connection edits and revocation mid-flight.
- `SessionBundle::sweep_stale` deletes all `<data_dir>/sessions/*` at startup.

## Tests

- All: `cargo test --workspace`. Many IPC tests are `#[cfg(unix)]`.
- Core: `cargo test -p manta-core` (`crates/manta-core/tests/*.rs` plus inline modules).
- Bridge: `cargo test -p manta-bridge --test bridge_integration`.
- CLI/MCP: `cargo test -p manta-cli` (`tests/cli_e2e.rs`, `tests/mcp_e2e.rs`).
- E2E: `cargo test -p manta-e2e` (SQLite only).
- App models: `cargo test -p manta-app --test agent_launch --test bridge_ui_wiring --test agent_status`.

## Common changes

- **New bridge method:**
  1. Add a variant to `BridgeMethod` in `ipc.rs` (optional fields `#[serde(default)]`).
  2. Handle it in `router::dispatch`, and map any new `MantaError` in `router::map_error`.
  3. Expose it in `manta-cli/src/lib.rs` `execute` and/or `mcp.rs::handle_tool_call` plus the tool lists.
  4. Add tests in `bridge_integration.rs` and `cli_e2e.rs`.
- **New engine:**
  1. Add `EngineKind` and a driver in `manta-drivers`.
  2. Add a classifier branch in `QueryClassifier::classify` / `dialect_for_engine` (`function_effect` if needed).
  3. Add engine notes in `skill::render_skill`.
- **New UI event:** add a `UiEvent` variant, send it from the router, and handle it in `Shell` (`panes/mod.rs`) and/or `state.rs`.
