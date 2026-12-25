# Structure Editor

Create Table and Alter Table editing. The core is a GPUI-free staged-edit model (`schema_edit::SchemaEditorState`). Validation and a dialect DDL compiler turn that state into WYSIWYG SQL, and the preview is exactly what executes. `StructureEditor` (a GPUI entity) renders sub-tabs for Columns, Indexes, Foreign Keys and DDL. It runs the compiled DDL atomically through `DriverAdapter::execute_write` and emits events so the hosting tab and the sidebar resync. Each engine's DDL is a `DdlDialect` resolved by `ddl::ddl_dialect` (`crates/manta-app/src/ddl/`, one file per family), and `SchemaCapabilities::for_engine` says which edits it allows. DuckDB is create only. MSSQL is not implemented (`Todo`); Druid, Pinot, MongoDB and Redis have no table DDL (`NotApplicable`).

## Key files
- `crates/manta-app/src/schema_edit/mod.rs`: state model: `EditorMode`, `SubTab`, `FkAction`, `RowState`, drafts, `SchemaCapabilities`, `ChangeSummary`, `DirtySubTabs`, `SchemaEditorState`, `type_presets`, helpers (`names_equal`, `is_integer_type`, `trimmed_non_empty`).
- `crates/manta-app/src/schema_edit/ddl.rs`: dialect compiler: `CompiledDdl`, `build_ddl`, `build_live_create_ddl`, the table-level SQL builders, and the per-engine alter compilers.
- `crates/manta-app/src/schema_edit/validate.rs`: `validate`, `ValidationIssue`, `ValidationTarget`.
- `crates/manta-app/src/views/structure_editor.rs`: `StructureEditor` GPUI entity (binary crate), plus `StructureEvent` and `EditorChrome`.
- `crates/manta-app/src/views/tabular_grid.rs`: hosts the Alter editor (`StructureEditor::new_alter`) under the Table tab's Data | Structure toggle and handles its events.
- `crates/manta-app/src/panes/mod.rs`: hosts the Create editor for `TabKind::NewTable` (`StructureEditor::new_create`) in `Shell.new_tables`, and handles `TableCreated`.
- `crates/manta-app/src/views/schema_inspector.rs`: `highlighted_sql`, used for DDL and preview highlighting.

## Core types & functions
- `EditorMode::Create { schema, table_name }` / `EditorMode::Alter { original: ObjectSchema }`.
- `SubTab { Columns (default), Indexes, ForeignKeys, Ddl }`.
- `FkAction { NoAction (default), Restrict, Cascade, SetNull, SetDefault }`: `ALL`, `as_sql()`, `from_sql(Option<&str>)` (an unknown or empty value becomes `NoAction`).
- `RowState { Unchanged, Added, Modified, Dropped }`. `ColumnState` holds the per-field `*_changed` flags.
- `ColumnDraft { id, original: Option<ColumnInfo>, name, data_type, nullable, default_value, is_primary_key, is_auto_generated, is_generated, on_update_expr, dropped }`.
- `IndexDraft { id, original, name, name_custom, columns, is_unique, is_primary, constraint_name, is_immutable, dropped }`.
- `ForeignKeyDraft { id, original, name, name_custom, columns, referenced_table, referenced_columns, referenced_database, on_delete, on_update, dropped }`.
- `SchemaCapabilities::for_engine(engine, is_create)`: flags `can_add_column`, `can_rename_column`, `can_drop_column`, `can_alter_column_def`, `can_edit_pk`, `can_edit_auto`, `can_alter_indexes`, `can_alter_foreign_keys`.
- `SchemaEditorState::new_create(engine, schema)`: seeds an `id` PK column: `INTEGER` on SQLite, `bigint` elsewhere. It is auto-increment except on DuckDB.
- `SchemaEditorState::new_alter(engine, original)`: wraps every column, index and FK as a draft with a stable `id`.
- Mutators (no-ops when capabilities forbid them):
  - columns: `add_column`, `update_column_name|type|default`, `toggle_column_nullable|pk|auto`, `revert_column`, `toggle_drop_column`
  - indexes: `add_index`, `update_index_name`, `set_index_columns`, `toggle_index_unique`, `toggle_drop_index`
  - foreign keys: `add_foreign_key`, `update_fk_name`, `set_fk_columns`, `set_fk_target`, `set_fk_on_delete|on_update`, `toggle_drop_fk`
  - whole draft: `discard_all`
- Queries: `summary() -> ChangeSummary`, `has_changes`, `dirty_tabs`, `effective_column_names`, `capabilities`, `is_read_only(access)`, `can_edit_column_def(id)`, `is_view`, `table_name`, `schema_name`.
- `build_ddl(&state) -> Result<CompiledDdl, Vec<ValidationIssue>>`.
- `CompiledDdl { statements, sql, transactional, has_drops, summary, note }`.
- `build_live_create_ddl(&state) -> String`: a reconstructed `CREATE TABLE` for the DDL sub-tab. It uses the placeholder name `new_table` while the name is empty.
- `build_rename_table_sql`, `build_truncate_table_sql`, `build_drop_table_sql`: used by `table_ops`.
- `type_presets(engine)`: the type-picker list per engine.
- `StructureEditor::new_create(..)` / `new_alter(..)`, `set_connection`, `reload_schema`, `set_available_tables`, `has_changes`, `header_controls`.
- `StructureEvent::{SchemaCommitted { object }, TableCreated { object }, OpenQueryRequested { sql }, DirtyChanged(bool)}`.
- `EditorChrome::{StandaloneTab, EmbeddedInTable}`: `shows_standalone_toolbar()`.

## How it works
1. **Open.**
   - New Table: `Shell` builds `StructureEditor::new_create` with `EditorChrome::StandaloneTab`. The Postgres default schema falls back to `public`. The schema list goes through `normalize_schemas`.
   - Structure mode in a Table tab: `tabular_grid.rs` builds `new_alter` with `EditorChrome::EmbeddedInTable` from the introspected `ObjectSchema`.
2. **Edit.** Inline cell edits (`begin_edit`, `commit_active_edit`, `step_edit` for Tab/Shift-Tab) and popovers (`ActivePopover`: Schema, IndexColumns, FkColumns, FkTargetTable, FkTargetColumns, FkOnDelete, FkOnUpdate) call the `SchemaEditorState` mutators. `sync_dirty` emits `DirtyChanged` when `has_changes()` flips.
3. **Row state.** Each row's state is derived, never stored. A draft with `original == None` is Added. A draft with `dropped` set is Dropped. A column with any field differing from `original` is Modified. Index and FK drafts are only Added, Dropped, or Unchanged; there is no index or FK modify.
4. **Auto names.** New index and FK names default to `idx_{table}_{cols}` / `fk_{table}_{cols}` (`auto_name`). They are refreshed on a table rename or column change until the user sets a name (`name_custom = true`).
5. **FK target columns.** `fetch_target_columns(table)` runs `driver.get_schema(db, Some(table))` per target. Results are cached in `target_columns: HashMap<table, TargetColumnsState>` and in-flight fetches are aborted per table. `auto_fill_single_pk_target` fills the referenced column when the target has a single PK.
6. **Validate.** `validate(state)` runs on every render. Issues map to `ValidationTarget::{Header, Column(id), Index(id), ForeignKey(id)}` for per-row error icons. Rules:
   - The table name is required (create mode).
   - At least one non-dropped column.
   - Column names are non-empty and unique (via `names_equal`), and data types are non-empty.
   - A PK column cannot be nullable.
   - At most one auto-increment column, and it must have an integer type. On SQLite it must be the single `INTEGER PRIMARY KEY`.
   - SQLite `ADD COLUMN … NOT NULL` needs a DEFAULT.
   - Index and FK names are unique and refer to existing, non-dropped columns. FK local and referenced column counts must match, and the referenced table is required.
7. **Compile (`build_ddl`).**
   - Create (`compile_create_statements`): one `CREATE TABLE` with column lines, `PRIMARY KEY (...)`, and FK clauses.
     - MySQL/MariaDB put secondary `INDEX` lines inside the CREATE.
     - Postgres/SQLite emit a separate `CREATE [UNIQUE] INDEX` statement for each secondary index.
     - Postgres auto-increment becomes `GENERATED BY DEFAULT AS IDENTITY`, unless the type is `serial*`.
     - MySQL gets `AUTO_INCREMENT` and an optional `ON UPDATE`.
     - SQLite with a single auto PK inlines `INTEGER PRIMARY KEY AUTOINCREMENT`.
   - Alter, Postgres (`compile_pg_alter`), in order:
     1. `DROP INDEX` for standalone indexes (constraint-backed indexes go into ALTER TABLE).
     2. `RENAME COLUMN` as separate statements, because Postgres forbids combining them with other actions.
     3. One combined `ALTER TABLE` holding: DROP CONSTRAINT for FKs and unique constraints, ALTER COLUMN TYPE / SET|DROP NOT NULL / SET|DROP DEFAULT, ADD COLUMN, DROP COLUMN, ADD FK.
     4. `CREATE INDEX` for new indexes.
   - Alter, MySQL/MariaDB (`compile_mysql_alter`): a **single** `ALTER TABLE` whose clauses run in this order:
     1. DROP FOREIGN KEY
     2. DROP INDEX
     3. RENAME COLUMN / CHANGE COLUMN (rename plus definition change) / MODIFY COLUMN (definition change only)
     4. ADD COLUMN
     5. DROP COLUMN
     6. ADD [UNIQUE] INDEX
     7. ADD FOREIGN KEY
   - Alter, SQLite (`compile_sqlite_alter`), in order:
     1. DROP INDEX (skips `sqlite_autoindex_*`)
     2. RENAME COLUMN
     3. ADD COLUMN
     4. DROP COLUMN
     5. CREATE INDEX

     There are no type, PK, or FK changes; the capabilities block them.
   - Alter, DuckDB and other engines: no statements.
   - FK clauses omit `ON DELETE` / `ON UPDATE` when the action is `NoAction`.
8. **Wrap (`wrap_compiled`).** `transactional = true` for Postgres and SQLite. If there is more than one statement, `sql` is wrapped in `BEGIN; … COMMIT;`. The MySQL note says DDL commits implicitly. `CompiledDdl.sql` is the exact text shown in the preview drawer and passed to `execute_write`.
9. **Commit (`StructureEditor::commit`).**
   1. It returns early if read-only, already committing, validation fails, or the SQL is empty.
   2. If `has_drops`, the first click only stores `drop_confirm_sql`, opens the preview, and shows `drop_warning`. A second click on **identical** SQL runs it (`needs_drop_confirmation`).
   3. It then spawns `driver.execute_write(db, sql)` on tokio, guarded by `commit_generation` and `commit_abort`. `cancel_commit` aborts.
   4. The run is recorded in `RunHistory` (`Source::Schema`).
   5. On success:
      - Create emits `TableCreated { object }`. `Shell` turns the NewTable tab into a Table tab (`replace_tab_with_table`) and reloads objects.
      - Alter rebuilds the baseline from `committed_object_schema(state)`, which remaps renamed columns, then emits `SchemaCommitted { object }`. `TableView` reloads the schema, the data and the tree.
   6. On failure, all staged edits are kept for retry.
10. **SQLite banner.** In Alter mode on SQLite, a banner explains the native limits. Its Open Query button emits `OpenQueryRequested { sql: "-- Alter \"{table}\"\n" }`.

## Persistence & config
- Nothing is persisted. Staged edits live only in `SchemaEditorState` inside the entity. Closing the tab loses them.
- The committed DDL is stored in run history (`RunHistory`, `Source::Schema`).
- Access policy comes from `ConnectionConfig.access_mode`. `AccessMode::ReadOnly`, or a view or materialized view object, makes the editor read-only (`is_read_only`, `capabilities()` returns all-false for views).

## Invariants & gotchas
- WYSIWYG: identifiers go through `manta_drivers::sql_util::{quote_ident, quote_qualified}`, and **default expressions are emitted verbatim (trimmed)**. Never re-quote or rewrite defaults, or the preview stops matching execution.
- Postgres tables are always schema-qualified, with `public` as fallback (`pg_schema_name`). Other engines use a bare `quote_ident`.
- Name comparison is case-sensitive only on Postgres (`names_equal`). Use it for every name collision or match check.
- Alter-mode capabilities:
  - PK and auto-increment cannot be edited on any engine.
  - SQLite cannot alter column definitions or FKs.
  - Generated columns (`is_generated`) are never definition-editable.
- Primary, driver-immutable, and `sqlite_autoindex_*` indexes are `is_immutable`, and they are skipped in DROP and CREATE output.
- `toggle_drop_column` on an Added column removes the row. On an existing column it toggles the `dropped` flag.
- `toggle_column_pk(on)` forces `nullable = false`. Turning PK off on SQLite also clears auto-increment.
- `toggle_column_auto` enforces a single auto column by clearing all others.
- Postgres column renames must stay separate statements emitted before the combined ALTER. Later clauses reference post-rename names (`remap_columns`).
- MySQL/MariaDB must stay one `ALTER TABLE` statement. Clause order matters: drop FKs and indexes before dropping columns.
- `reload_schema` is ignored while edits exist or a commit is running, so external refreshes never clobber staged work.
- `drop_confirm_sql` is tied to the exact SQL text. Any further edit re-arms the confirmation. Keep this behaviour for destructive changes.
- `has_changes()` is true in create mode as soon as the table name is non-empty, even with only the seeded `id` column.

## Tests
- `crates/manta-app/tests/schema_edit.rs`: state model (row states, capabilities, mutators, presets, validation targets).
- `crates/manta-app/tests/schema_edit_ddl.rs`: exact DDL per dialect (create/alter ordering for PG, MySQL/MariaDB, SQLite), validation rejection, live DDL, PG serial and SQLite composite PK edge cases, table-level helpers. It uses `manta_drivers::sqlite::SqliteDriver` for SQLite execution.
- Unit tests in `src/views/structure_editor.rs` (`mod tests`, `mod footer_fold_tests`): WCAG colours, `normalize_schemas`, `filter_type_presets`, SQLite field locks, drop confirmation, `drop_warning`, `committed_object_schema` rename remap, `auto_lock_reason`, responsive folding.
- `tests/staged_edits.rs` covers grid cell `StagedEdits`, not schema edits.
- Run:
  - `cargo test -p manta-app --test schema_edit --test schema_edit_ddl`
  - `cargo test -p manta-app --bin manta-app structure_editor`

## Common changes
- **Add an engine:**
  1. Extend `is_supported_sql_engine` (ddl.rs) and `SchemaCapabilities::for_engine`.
  2. Add branches to `format_create_column_line` and `compile_alter_statements` (new `compile_<engine>_alter`), plus `type_presets` and `is_integer_type`.
  3. Add dialect cases to `tests/schema_edit_ddl.rs`.
- **New column attribute (for example comment):**
  1. Add a field to `ColumnDraft` and `ColumnState` (`state()` diff).
  2. Add a mutator on `SchemaEditorState`.
  3. Emit it in the create and alter compilers.
  4. Map it back in `committed_object_schema`.
  5. Add a cell in `render_columns_tab` / `editable_column_fields`.
- **New validation rule:** add it in `validate.rs` (`validate_columns` / `_indexes` / `_foreign_keys`) with the correct `ValidationTarget`, so the row icon shows. Add a test.
- **New FK action:** extend `FkAction`, `ALL`, `as_sql` and `from_sql`. `render_fk_action_cell` iterates `FkAction::ALL`.
- **Change commit side effects:** edit `StructureEditor::commit`, plus the event handlers in `panes/mod.rs` (NewTable) and `views/tabular_grid.rs` (Alter).
