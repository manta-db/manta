# manta-bridge

the security boundary between coding agents and your databases.

runs a local Unix domain socket server inside `manta-app` that authenticates every `manta` CLI call, enforces connection policy, executes allowed reads, and routes mutations through the approval manager.

## how it works

- **transport** (`transport.rs`, Unix-only) — NDJSON over a Unix domain socket, one request per line and one response per line; replaces stale socket files on startup and refuses to start if another bridge is already listening.
- **auth** (`auth.rs`) — per-agent session tokens scoped to one connection (`SessionScope`: connection id/name, engine, access mode, environment tag).
- **routing** (`router.rs`) — dispatches `status`, `schema`, `query`, `mutate`, `wait`, and `open`, emitting `UiEvent`s back to the desktop app (approval drawer updates, tab opens).

## test

```bash
cargo test -p manta-bridge
```
