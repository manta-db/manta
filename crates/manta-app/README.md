# manta-app

native desktop database workspace built on Rust and GPUI.

## architecture

`manta-app` splits into two halves so logic stays fast to test without spawning a GPU window:

- **library half (`src/lib.rs` and top-level modules)** — GPUI-free state models and pure logic: workspace state, SQL query runner/params/history/library, editable data grid & staged edits, FK navigation, schema structure editor & dialect DDL compiler, `EXPLAIN` tree parser, CSV/JSON/SQL export, connection dialog/URL parsing, and agent launch wiring.
- **UI half (`src/main.rs`, `src/views/`, `src/panes/`, `src/ui/`)** — GPUI window chrome, theme tokens, explorer, query editor, data grid, structure editor, approval drawer, and embedded agent terminal tabs.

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
```
