# manta-app

native desktop database workspace built on Rust and GPUI.

## architecture

`manta-app` splits into two halves so logic stays fast to test without spawning a GPU window (see [`docs/README.md`](../../docs/README.md) for per-feature notes):

- **library half (`src/lib.rs` and top-level modules)** — GPUI-free state models and pure logic across all 21 engines:
  - workspace layout, tabs, panes, command palette, shortcuts, `manta://` deep links, and session persistence.
  - SQL query runner, context-aware autocomplete, formatter, `:parameters`, Vim mode, multi-statement scripts, query history, insights, and saved query library.
  - editable data grid, staged row edits, visual filters, FK navigation/peeking, cell inspector, **data rewind** snapshots, charts, spatial maps, and offline data files (CSV/TSV/JSON/XLSX via DuckDB).
  - visual structure editor, unified `DdlDialect`, ER diagrams (SVG/PNG/Mermaid), schema & row compare/sync, cross-engine data transfer, backup/restore, and server dashboard.
  - connection dialog/URL parser, connection importers (TablePlus, DBeaver, DataGrip, Sequel Ace, Navicat, Beekeeper), `.manta` bundles, project detection, coding agent launch/status/accounts/usage, workspace MCP settings, signed auto-updater, and Pro license validation.
- **UI half (`src/main.rs`, `src/views/`, `src/panes/`, `src/ui/`)** — GPUI window chrome, 14 built-in themes + VS Code theme import, explorer, editors, data grid, approval drawer, settings pages, and embedded agent/CLI terminal tabs.

## assets

- `assets/logo/` — Manta icons (`desktop/manta-*.png`, embedded 256px X11 window icon) and Linux `manta.desktop` entry matching `APP_ID = "manta"`.
- `assets/brand/` — database engine and coding agent logos (Simple Icons, LobeHub); see [`assets/brand/NOTICE.md`](assets/brand/NOTICE.md).
- `assets/fonts/` — embedded Geist and JetBrains Mono fonts (SIL OFL 1.1).

## build & run

build alongside `manta-cli` so the `manta` binary sits next to `manta-app`:

```bash
cargo build -p manta-app -p manta-cli
target/debug/manta-app
```

## test

```bash
cargo test -p manta-app
cargo test -p manta-app --test engine_registry_contract
```
