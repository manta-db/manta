# Manta technical docs

Per-feature technical notes written for AI coding agents (and humans) who modify this codebase. Each file under `features/` follows the same layout: purpose, key files, core types, how it works, persistence, invariants & gotchas, tests, common changes. Code is referenced by path + symbol name; verify against the source before relying on a detail.

Start with [architecture](features/architecture.md).

## Core & agents
- [architecture](features/architecture.md) — the 7 crates, dependency direction, request path agent -> CLI/MCP -> IPC -> bridge -> classifier/policy -> approval -> driver.
- [agent-bridge-cli-mcp](features/agent-bridge-cli-mcp.md) — `manta-bridge` IPC server, `manta` CLI commands, `manta mcp` stdio server, per-launch wiring.
- [approval-and-classifier](features/approval-and-classifier.md) — SQL/Mongo/Redis statement classification, `AccessMode` policy, approval drawer.
- [coding-agents](features/coding-agents.md) — supported agents, detection, launch/resume, accounts, usage, embedded terminal.

## Data access
- [drivers](features/drivers.md) — `DriverAdapter` per engine (24 engines), cancellation, value mapping, adding an engine.
- [connections](features/connections.md) — `ConnectionConfig`, keyring secrets, SSH/SOCKS5 tunnels, TLS, cloud discovery, profiles, project detection, deep links.
- [connection-import](features/connection-import.md) — importing connections from TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat, Beekeeper.

## Query & results
- [query-editor](features/query-editor.md) — SQL editor, run flow, autocomplete, formatting, parameters, vim mode, saved queries.
- [query-history](features/query-history.md) — `history.db`, history drawer, insights.
- [explain-plan](features/explain-plan.md) — EXPLAIN parsing per engine, plan layout and compare.
- [data-grid](features/data-grid.md) — table/result grids, editing & staged row ops, filters, copy formats, FK peek, cell inspector.
- [charts-and-maps](features/charts-and-maps.md) — chart and map panels over query results.
- [data-files](features/data-files.md) — opening CSV/TSV/JSON/JSONL/XLSX without a connection.

## Schema
- [schema-explorer](features/schema-explorer.md) — sidebar database tree, object loading, table operations.
- [structure-editor](features/structure-editor.md) — staged create/alter table, DDL compiler per engine, validation.
- [er-diagram](features/er-diagram.md) — ER model, layout, edge routing, layout persistence, SVG/PNG export.

## Data movement
- [compare-sync](features/compare-sync.md) — schema and row compare, sync script generation, presets.
- [data-transfer](features/data-transfer.md) — copy tables between connections/engines.
- [backup-restore](features/backup-restore.md) — pg_dump/mysqldump/mongodump and built-in SQLite/DuckDB/key-value backup and restore.
- [data-rewind](features/data-rewind.md) — encrypted undo snapshots for grid commits.
- [import-export](features/import-export.md) — CSV/JSON/XLSX/SQL import, CSV/JSON/SQL/XLSX/Parquet export, `.manta` bundle.

## App
- [app-shell-and-state](features/app-shell-and-state.md) — startup, global state, panes/tabs, workspace persistence, command palette, shortcuts.
- [app-languages](features/app-languages.md) — the languages of the app, translation catalogs, how to add a text.
- [ui-and-themes](features/ui-and-themes.md) — design tokens, theme catalog/runtime, VS Code theme import, components.
- [server-dashboard](features/server-dashboard.md) — sessions/metrics dashboard.
- [updater](features/updater.md) — signed manifest, download/stage/apply/relaunch.
- [license](features/license.md) — Pro license activation/validation, pro gate.
- [build-and-packaging](features/build-and-packaging.md) — build, cargo features, packaging per OS, CI, tests.
