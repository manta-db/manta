# manta-cli

builds the `manta` binary — the CLI and built-in stdio MCP server through which coding agents and external MCP clients reach your databases.

talks NDJSON over local IPC to `manta-bridge` (Unix domain sockets on Linux/macOS, Named Pipes on Windows).

## commands

```text
manta status
manta schema [object]
manta query <statement> [--limit N] [--open-tab]
manta mutate <statement> --reason <why> [--preview <read query>]
manta wait <approval-id>
manta open <object>
manta mcp [--socket <path>] [--token <token>]
```

every command accepts `--json`.

- `manta mcp` starts a newline-delimited JSON-RPC 2.0 stdio MCP server (protocol `2025-03-26` and `2024-11-05`) exposing worktree or workspace tools (`status`, `list_connections`, `list_databases`, `get_schema`, `query`, `mutate`, `wait_approval`, `open_object`) and `manta://` schema resources.
- hidden hook subcommands (`agent-status`, `claude-statusline`) report live agent state and Claude Code rate-limit telemetry back to `manta-app`.

## environment variables

injected automatically when an agent terminal is launched from `manta-app` (or set in an external MCP client's config):

- `MANTA_SOCKET` — path to the bridge endpoint (falls back to the platform default socket/pipe for `manta mcp`).
- `MANTA_TOKEN` — per-agent session token or workspace MCP token.
- `MANTA_WAIT_SECS` — optional wait timeout override for `mutate` / `wait`.

## exit codes

| code | meaning |
|---|---|
| `0` | ok / executed |
| `1` | error, blocked by policy, or execution failed |
| `2` | mutation rejected by user |
| `3` | still pending approval (prints `manta wait <id>`) |
| `4` | approval expired or cancelled |

## build & test

```bash
cargo build -p manta-cli
cargo test -p manta-cli
```
