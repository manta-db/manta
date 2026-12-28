# manta-core

pure-rust domain layer shared by every crate in the workspace — zero UI and zero database driver dependencies.

## modules

- `engine_spec` — declarative `EngineSpec`, `SqlSyntaxSpec`, `EngineFeatures`, `ReleaseStatus`, and `DialectSupport<T>` for all 24 engines.
- `classifier` — parses and classifies SQL (`sqlparser`), MongoDB MQL, and Redis commands before they reach a driver, enforcing dialect-inherited dangerous-function blocklists.
- `policy` — combines `ExecutionIntent` (`Read` / `Mutate`) with a connection's `AccessMode` (`read-only`, `approval-required`, `auto-approve`) into `Allow`, `NeedsApproval`, or `AutoApprove`.
- `approval` — approval queue state machine (`pending`, `approved`, `rejected`, `expired` / `cancelled`).
- `connection` — `ConnectionConfig`, `EngineKind` (SQLite, PostgreSQL, MySQL, MariaDB, DuckDB, ClickHouse, Microsoft SQL Server, Redis, Valkey, KeyDB, Dragonfly, MongoDB), environment tags, tunnel/TLS/proxy/cloud auth settings, and secret contracts.
- `driver` — async `DriverAdapter` trait, `Value` cell model, query/schema/routine/import types, pagination, and `DriverRegistry`.
- `ipc` — NDJSON request/response, workspace MCP catalog, and `UiEvent` types shared by `manta-bridge`, `manta-cli`, and `manta-app`.
- `agent`, `agent_detect`, `agent_resume`, `agent_account`, `agent_usage`, `codex_notify`, `skill` — detection, launch specs, permission presets, session bundles, provider session resume, isolated multi-account env, usage/quota collectors, and engine-tailored `MANTA_SKILL_MD` rendering for all 10 built-in agents and custom CLI profiles.
- `error` — shared `MantaError` and `Result` (redacts sensitive SSH host-key material in `Debug`).

## test

```bash
cargo test -p manta-core
```
