# Compare & Sync

Compares two endpoints (connection + database + optional PG schema) either by schema (tables, columns, indexes, FKs, views, functions, procedures, triggers) or by rows of one common table, then compiles a target-dialect SQL script that makes Target match Source for the user's checked selection, previews it, and optionally executes it against Target. The diff/SQL engines are GPUI-free (`manta_app::compare`, lib crate); the UI is a single tab view (`CompareSyncView`, bin crate).

## Key files
- `crates/manta-app/src/compare/mod.rs` — shared types: `CompareMode`, `DiffStatus`, `EndpointSpec`, `SyncCapability`, engine compatibility.
- `crates/manta-app/src/compare/schema_diff.rs` — schema diff model, type/default normalization, structural index/FK matching, DDL-object diff, selection helpers.
- `crates/manta-app/src/compare/schema_sql.rs` — FK-ordered multi-phase DDL compiler, `CompiledSyncScript`.
- `crates/manta-app/src/compare/row_diff.rs` — column alignment, bounded ordered streaming, value canonicalization, keyed row diff.
- `crates/manta-app/src/compare/row_sql.rs` — row sync DML compiler (INSERT/UPDATE/DELETE) and cross-engine literal coercion.
- `crates/manta-app/src/compare/presets.rs` — named presets persisted to JSON.
- `crates/manta-app/src/views/compare_sync.rs` — `CompareSyncView` (3-pane IDE diff UI), plus `mod helpers` holding session state and pure gate functions.
- `crates/manta-app/src/panes/mod.rs` — creates `CompareSyncView` and handles `CompareSyncEvent`.

## Core types & functions
- `CompareMode` — `Schema` (default) | `Rows`; serde snake_case.
- `DiffStatus` — `OnlySource`, `Different`, `OnlyTarget`, `Identical`.
- `EndpointSpec` — connection id/name, `engine`, `env_tag`, `access_mode`, `database`, `schema` (PG only).
- `SyncCapability` / `sync_capability(mode, src, tgt)` — `TargetReadOnly` if target `AccessMode::ReadOnly`; `CrossEngineReadOnly` for schema mode across incompatible engines; else `Full`.
- `engines_schema_sync_compatible(src, tgt)` — PG↔PG, SQLite↔SQLite, MySQL/MariaDB↔MySQL/MariaDB only.
- `schema_diff::diff_schemas(src_engine, tgt_engine, src_objects, tgt_objects, src_schema, tgt_schema) -> SchemaDiff` — table-level diff (`kind == "table"` only, filtered to active schema).
- `schema_diff::diff_ddl_objects(src, tgt, src_engine, tgt_engine) -> Vec<DdlObjectDiff>` — views/routines/triggers compared by `normalize_ddl` text.
- `schema_diff::normalize_type(engine, raw)`, `normalize_ddl(ddl)`, `diff_ddl_lines(src, tgt)` — normalization and side-by-side line diff.
- `SchemaDiff` — `tables: Vec<TableSchemaDiff>`, `objects: Vec<DdlObjectDiff>`; methods `counts`, `select_safe`, `select_all`, `clear_selection`, `toggle_table`, `toggle_item`, `toggle_object`.
- `TableSchemaDiff` / `SchemaDiffItem` / `SchemaItemPayload` — per-table items (Column/Index/ForeignKey) carry typed `ColumnInfo`/`IndexInfo`/`ForeignKeyInfo` payloads plus `destructive`, `unsupported_reason`, `checked`.
- `schema_sql::compile_schema_sync(diff, target_engine, target_schema) -> CompiledSyncScript`.
- `CompiledSyncScript` — `statements`, `sql` (joined, wrapped in `BEGIN;…COMMIT;` if `wrap_tx` and >1 stmt), `note`, `destructive_count`, `skipped_unsupported`, `validation_issues`; `is_empty`, `preview_sql(max)`.
- `row_diff::ROW_COMPARE_CAP` — 50_000 rows per side.
- `row_diff::fetch_and_diff_rows(...)` — concurrent capped stream of both sides + diff.
- `row_diff::diff_rows_in_memory(...)` — same diff over pre-fetched rows (tests/offline).
- `row_diff::build_ordered_select_sql(engine, schema, table, columns, key_columns, where_filter)` — `SELECT … WHERE (filter) ORDER BY keys ASC`, policy-checked.
- `row_diff::values_equal(a, b, src_type, dst_type)` — target-type-aware equality (bool/int, JSON canonical, decimal normalization).
- `RowDiffResult` — aligned columns, `entries: Vec<RowDiffEntry>`, truncation flags, `duplicate_source_keys`/`duplicate_target_keys`; `is_truncated`, `counts`, `select_safe`, `select_all`, `clear_selection`.
- `row_sql::compile_row_sync(diff, target_engine, target_object_ref) -> CompiledSyncScript`.
- `row_sql::coerce_and_format_literal(target_engine, target_col, value)` — PG bool from 0/1, bool→0/1 for integer targets, JSON text→JSON literal.
- `presets::ComparePreset`, `PresetEndpoint`, `ComparePresetStore::{default_path, load_from, save_to, upsert, delete}`.
- `views::compare_sync::CompareSyncView` — `new`, `set_connections`, `header_controls`, `has_confirm_open`, `focus_confirm_overlay`, `render_confirm_overlay`.
- `CompareSyncEvent` — `OpenInQuery { target_key, sql }`, `TargetMutated(WorktreeKey)`.
- `helpers::CompareSessionState` — endpoints (`EndpointSlot`), diffs, selection, `cached_script`, `compare_gen`; `recompile_script`, `cancel_compare`.
- `helpers::apply_block_reason(...) -> Option<ApplyBlockReason>` — single gate for Apply Sync.
- `helpers::can_confirm_prod_apply(target, typed)` — Prod targets require typing the DB name.

## How it works
Schema mode (`CompareSyncView::run_schema_compare`):
1. Bump `compare_gen`, cancel any prior job, spawn on the tokio runtime.
2. Fetch both drivers via `ConnectionManager::driver`, then `get_schema(database, None)` on each concurrently.
3. `fetch_endpoint_ddl_objects` collects views/routines/triggers DDL per side.
4. `diff_schemas` + `diff_ddl_objects` build `SchemaDiff`. Name matching is case-sensitive only when both sides are PG.
5. On completion (ignored if `compare_gen` changed), store diff, `recompile_script()` → `compile_schema_sync`.
6. Every checkbox toggle re-runs `recompile_script`; the bottom SQL pane shows `preview_sql(SQL_PREVIEW_MAX_STMTS = 300)`.

Schema script phase order in `compile_schema_sync` (cross-engine returns an empty script with `NOTE_CROSS_ENGINE`):
0. Drop triggers, then functions/procedures, then views (OnlyTarget, checked).
1. Drop FKs on Different tables.
2. Create OnlySource tables, Kahn topo sort; cyclic FKs deferred to phase 4 (on SQLite this is a validation issue).
3. Alter Different tables via `schema_edit::SchemaEditorState::new_alter` (reuses schema-edit DDL generation and validation).
4. Add deferred + new FKs.
5. Drop OnlyTarget tables, child-before-parent, never `CASCADE`.
6. Create/replace views (drop first on SQLite or when DDL lacks `CREATE OR REPLACE`).
7. Create functions/procedures, then triggers (drop first for triggers, non-PG, or no `OR REPLACE`).
`wrap_tx` is true for PG and SQLite; MySQL/MariaDB uses `NOTE_MYSQL_IMPLICIT` (DDL autocommits per statement).

Rows mode (`start_compare` → `run_rows_compare`):
1. Requires a selected common table (`compute_common_tables`) and ≥1 key column.
2. WHERE filter is validated with `check_filter` against both sides (read-only).
3. `fetch_and_diff_rows` aligns columns by name (`align_columns`; keys must exist on both sides, no duplicates), streams both sides ordered by key in batches of 500 up to `ROW_COMPARE_CAP`.
4. Rows are indexed by canonical key; keys appearing more than once on a side become `KeyBucket::Duplicate`, are excluded from entries, and counted in `duplicate_*_keys`.
5. `compile_row_sync` emits INSERT for checked `OnlySource`, UPDATE for `Different`, DELETE for `OnlyTarget` (counted destructive). Generated/non-writable target columns are skipped. Always `wrap_tx = true`.

Apply (`execute_apply_sync`):
1. `apply_block_reason` must return `None`; Prod targets need `can_confirm_prod_apply`.
2. Each statement is re-checked with `check_execution(engine, access_mode, ExecutionIntent::Mutate, stmt)`.
3. `driver.execute_script(database, statements, wrap_tx, None)`.
4. Success: toast with counts, mark target objects stale, emit `TargetMutated`. Failure: sticky toast (rolled back only if `wrap_tx`).
"Open in Query" emits `OpenInQuery` with the full script; the shell opens a query tab on the target worktree.

## Persistence & config
- Presets: `<config_dir>/manta/compare_presets.json` (`dirs::config_dir()`), pretty JSON array of `ComparePreset`. Written atomically (temp `json.tmp.<pid>` + `sync_all` + rename), mode 0600 on Unix. Load failures yield an empty list silently.
- `upsert` matches by `id` or case-insensitive trimmed `name` (a same-name save overwrites).
- Presets store connection ids only; `apply_preset_to_session` errors if a connection was deleted.
- No other state persists; diffs live in `CompareSessionState` per tab.

## Invariants & gotchas
- Apply is blocked when: comparing/applying, no target/db, target read-only, cross-engine schema mode, rows truncated (`RowsTruncated`), any `validation_issues`, or empty script. Keep all gating in `apply_block_reason`; UI buttons and `execute_apply_sync` both call it.
- Truncated row diffs must never be applied: OnlyTarget rows beyond the cap would be wrongly deleted/missed.
- Duplicate keys are silently excluded from the diff; only counts surface.
- `select_safe` never checks destructive items (drops, index/FK recreations, OnlyTarget rows). Index/FK `Different` is destructive (drop + recreate).
- Immutable/engine-managed indexes (`is_immutable`, SQLite `sqlite_autoindex_*`) get `unsupported_reason` and are skipped.
- Cross-engine DDL objects are always `unsupported_reason = "Cross-engine DDL sync is read-only"`; objects with hidden source DDL are unsupported.
- Row sync key predicates use target values for DELETE; target table name casing comes from the common-table mapping (`recompile_script`), not `diff.table_name`.
- Async results are discarded when `compare_gen` changed; preserve that check when adding jobs.
- Phase 3 strips checked FK drops from the editor state so `DropColumn` validation still sees unchecked FKs.
- Phase 5 never uses CASCADE; rely on topo order + validation issues instead.

## Tests
- Engine unit tests: `#[cfg(test)] mod tests` in each `src/compare/*.rs` (schema_sql includes SQLite end-to-end apply via `SqliteDriver`). Run: `cargo test -p manta-app --lib compare::`.
- View/helper tests: `mod tests` and `mod header_tests` in `src/views/compare_sync.rs` (apply gate, PG schema list, bulk selection, preset load errors, contrast). Run: `cargo test -p manta-app --bin manta-app compare_sync`.

## Common changes
- New engine support: extend `engines_schema_sync_compatible`, `normalize_type`, `is_case_sensitive` (both diff files), and `wrap_tx`/`note` in `compile_schema_sync`.
- New schema item kind: add `SchemaItemKind` + `SchemaItemPayload` variant, produce items in `diff_matching_table`, emit SQL in the right phase in `compile_schema_sync`, update `select_safe` semantics.
- New apply precondition: add an `ApplyBlockReason` variant, check in `apply_block_reason`, message in `apply_block_message`, test in `apply_gate_blocks_*`.
- Change row cap: edit `ROW_COMPARE_CAP`; `RowsTruncated` gate keeps apply safe.
- New preset field: add to `ComparePreset` with `#[serde(default)]` for backward compatibility, then apply it in `apply_preset_to_session` and capture it in `commit_save_preset`.
