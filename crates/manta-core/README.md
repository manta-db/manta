# manta-core

pure-rust domain layer shared by every crate in the workspace — zero UI and zero database driver dependencies.

## modules

- `classifier` — parses and classifies SQL statements via `sqlparser` before they reach a driver.
- `policy` — combines `ExecutionIntent` (`Read` / `Mutate`) with a connection's `AccessMode` (`read-only`, `approval-required`, `auto-approve`) into `Allow`, `NeedsApproval`, or `AutoApprove`.
- `approval` — approval queue state machine (pending, approved, rejected, expired/cancelled).
- `connection` — connection configs, engine kinds (`SQLite`, `PostgreSQL`, `MySQL`, `MariaDB`), environment tags, and secret contracts.
- `driver` — async `DriverAdapter` trait, query/schema types, pagination, and `DriverRegistry`.
- `ipc` — NDJSON request/response and `UiEvent` types shared by `manta-bridge`, `manta-cli`, and `manta-app`.
- `agent` & `skill` — launch specs for Claude Code, Codex, and custom CLI agents, passing `MANTA_SKILL_MD` over CLI flags without touching the bound repo.
- `error` — shared `MantaError` and `Result`.

## test

```bash
cargo test -p manta-core
```
