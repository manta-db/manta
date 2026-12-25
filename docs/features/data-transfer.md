# Data Transfer (Copy table / database between connections)

Copies one table, or a selected set of tables from a database, into another database on the same or a different connection, possibly a different engine. It maps column types between the SQL engines through a `CanonicalType` pipeline (one `TypeMapper` per engine, resolved by `transfer::type_mapper`), emitting warnings for lossy conversions. It can generate `CREATE TABLE` DDL on the target and stream rows in batched `INSERT`s, with progress and cancellation. The engine is GPUI-free (`manta_app::transfer`). The modal is `TransferDialog` (bin crate).

## Key files
- `crates/manta-app/src/transfer.rs` — type mapping, plan/DDL builder, safety validation, single and multi-table runners, FK ordering.
- `crates/manta-app/src/views/transfer_dialog.rs` — `TransferDialog` modal (single-table and multi-table/database modes).
- `crates/manta-app/src/panes/mod.rs` — `open_transfer_dialog`, `open_database_transfer_dialog`, `close_transfer_dialog`; handles `TransferEvent`.
- `crates/manta-app/src/panes/database_panel.rs`, `crates/manta-app/src/panes/explorer_pane.rs` — menu entry points.
- `crates/manta-app/src/export/value_text.rs` — `sql_literal`, `is_exact_number_type` used to render INSERT values.

## Core types & functions
- `TRANSFER_READ_BATCH` (500) — rows per `stream_read` batch; `TRANSFER_INSERT_BATCH` (100) — rows per multi-row `INSERT`.
- `same_type_family(src, dst)` — same engine, or MySQL↔MariaDB; types are then copied verbatim.
- `map_column_type(src_engine, dst_engine, source_type) -> MappedType` — `target_type` + optional `warning` (arrays→JSONB/JSON/TEXT, ENUM/SET→VARCHAR(255)/TEXT, etc.).
- `MappedColumn`, `TransferPlan { create_ddl, columns, warnings }`.
- `build_transfer_plan(source, src_engine, dst_engine, target_table_ref, if_not_exists)` — skips generated columns, keeps `NOT NULL` + composite `PRIMARY KEY`; no defaults, indexes or FKs.
- `validate_transfer_target(...)` — single-table safety rules (see Invariants).
- `TransferProgress { copied_rows: Arc<AtomicU64>, cancel: Arc<AtomicBool> }`.
- `TransferRequest`, `TransferSummary`, `run_table_transfer(req, progress)`.
- `order_tables_by_fk(tables)` — parents before children; cycles and disconnected tables fall back to case-insensitive alphabetical order.
- `MultiTableTransferStatus` — `Pending | Running | Done | Failed | Skipped`.
- `MultiTableProgress { statuses: Arc<Mutex<Vec<_>>>, cancel }` — `new`, `snapshot`.
- `MultiTableTransferRequest` (adds `table_prefix`, `if_not_exists`, `continue_on_error`), `MultiTableTransferSummary`, `run_multi_table_transfer(req, progress)`.
- `views::transfer_dialog::TransferDialog` — `new` (single table), `new_database` (multi), `focus_initial`, `is_running`.
- `TransferEvent` — `Completed(WorktreeKey)` (target), `Closed`.

## How it works
Single table (`TransferDialog::start_transfer`):
1. The dialog loads the source `ObjectSchema` and the target connection's database list. The default target is the first non-read-only connection.
2. On Start it calls `validate_transfer_target`, then `build_transfer_plan`. The DDL preview and warnings come from the same plan.
3. A tokio job gets both drivers from `ConnectionManager::driver` and runs `run_table_transfer`.
4. `run_table_transfer`:
   - If `create_table`, runs `plan.create_ddl` via `execute_write`.
   - If `copy_data`, spawns `stream_read(ReadSource::Object { filter: None, sort: [] }, 500)`.
   - On `ReadBatch::Columns`, resolves the source index for each plan column, matching names case-insensitively. Any missing column aborts the run.
   - For each 100-row chunk, it builds `INSERT INTO <qualified> (cols) VALUES (...), ...;` with `sql_literal(dst_engine, value, is_exact_number_type(target_type))` and runs `execute_write`.
   - It updates `copied_rows` and checks `cancel` between batches and chunks.
5. A GPUI poll task re-renders every 150 ms while running. On success the dialog emits `TransferEvent::Completed(target_key)`, and the shell refreshes that worktree.

Multi-table / database (`new_database` → `load_all_source_tables` → `start_multi_transfer`):
1. Source tables are loaded and ordered with `order_tables_by_fk`. The user checks tables, enters an optional prefix (reusing `target_table_input`), and sets `continue_on_error`.
2. `run_multi_table_transfer` processes tables one at a time. The target name is `prefix + table.name`. The PG schema is kept only when the target is Postgres.
3. Each table gets its own `build_transfer_plan` and `run_table_transfer`. A side task copies the row count into the status vector every 120 ms.
4. If a table fails and `continue_on_error` is false, the run stops with an error. Once cancelled, the remaining tables are set to `Skipped`.
5. `Completed` is emitted only if `tables_succeeded > 0`.

`cancel_or_close` sets both cancel flags while running; otherwise it emits `Closed`.

## Persistence & config
- None. Dialog state is in-memory only. No settings are persisted.

## Invariants & gotchas
- Not transactional. A failure or cancel leaves the created table and any rows already inserted. The error text includes `Failed after copying N row(s)`.
- `if_not_exists` plus an existing target table means rows are appended to that table. Nothing is truncated.
- Single-table safety rules live in `validate_transfer_target`: at least one of create/copy is set, target is not read-only, database and table are non-empty, target is not the same connection+db+table (case-insensitive), and Prod targets need the typed DB name.
- Multi-table safety rules (read-only target, same-db prefix, Prod confirmation) live in `TransferDialog::multi_validation_error`. `render_multi_table_modal` uses it to disable Start, and `start_multi_transfer` re-checks it before spawning. Add new rules there, not in the render code.
- Same-db multi duplication requires a non-empty prefix. Otherwise the run would insert into the source tables.
- Only writable (non-generated) columns are copied. Defaults, indexes, FKs, checks and identity/auto-increment settings are not reproduced.
- The type mapping is lossy across engines. Surface every `MappedType.warning` in the plan and do not drop it.
- Values are inlined as SQL literals (no bind params). Literal escaping correctness depends on `export::value_text::sql_literal`.
- After cancel, `run_table_transfer` drops the receiver and awaits the read task. The write error takes precedence over the read error.

## Tests
- `crates/manta-app/src/transfer.rs` `mod tests`: type mapping and warnings, plan DDL, safety guards, a live SQLite→SQLite transfer, FK ordering with cycles. Run: `cargo test -p manta-app --lib transfer::`.
- No dialog tests exist in `transfer_dialog.rs`.

## Common changes
- Add or adjust a type mapping: edit `map_column_type`, add the case to `cross_engine_type_mapping_and_warnings`.
- Support a new engine: add arms in `map_column_type`. Check `quote_ident`/`quote_qualified`/`sql_literal` support in `manta_drivers::sql_util` and `export::value_text`.
- Change batch sizes: `TRANSFER_READ_BATCH` / `TRANSFER_INSERT_BATCH`. Keep `INSERT` statement size under engine packet limits (MySQL `max_allowed_packet`).
- Add a safety rule: add it to `validate_transfer_target` and to the multi-mode `validation_err`, and extend `safety_guards_block_readonly_self_and_unconfirmed_prod`.
