# manta-bridge

the security boundary between coding agents (or external MCP clients) and your databases.

runs a local IPC server inside `manta-app` (Unix domain sockets on Linux/macOS, owner-restricted Named Pipes on Windows) that authenticates every `manta` CLI and `manta mcp` call, enforces connection policy and query timeouts, executes allowed reads, and routes mutations through the approval manager.

## how it works

- **transport** (`transport.rs`) — NDJSON over Unix domain sockets (`0600` inside a `0700` dir) or Windows Named Pipes (`\\.\pipe\manta-bridge-<hash>` with owner+SYSTEM DACL and remote clients rejected), one request per line and one response per line; removes stale Unix sockets on startup and refuses to start if another bridge is already listening.
- **auth** (`auth.rs`) — two token scopes:
  - **worktree session tokens** — 256-bit per-agent tokens bound to one `(connection, database)` (`SessionScope`).
  - **workspace MCP token** — constant-time checked token for external MCP clients via `WorkspaceCatalogStore`, respecting per-connection enable/disable lists.
- **routing** (`router.rs`) — dispatches `status`, `schema`, `query`, `mutate`, `wait`, `open`, `capabilities`, `list_connections`, `list_databases`, `agent_status`, and `launch`, emitting `UiEvent`s back to `manta-app` (approval drawer updates, tab opens, live agent status).

## test

```bash
cargo test -p manta-bridge
```
