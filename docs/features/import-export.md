# Import, Export & `.manta` Bundles

Covers three separate pipelines:
- **Import** streams CSV, TSV, JSON array, JSONL or XLSX into an existing or new table, or runs `.sql`/`.sql.gz` scripts against a database. It infers types, coerces values, applies a per-row error policy, and writes rejected rows to a temp file.
- **Export** streams query or table rows to CSV, JSON/JSONL, SQL INSERT, XLSX, Markdown, HTML, XML or Parquet. It writes to a temp `.part` file and renames it into place atomically.
- **`.manta` bundles** export and import connection definitions. Plain bundles are Git-safe. Encrypted bundles use a passphrase and carry secrets. Linked Connection Folders sync team `.manta` files.

The domain logic is GPUI-free in the lib crate (`manta_app::{import, export, manta_bundle}`). The dialogs and status UI are in the bin crate (`src/views`).

## Key files
Import:
- `crates/manta-app/src/import/mod.rs` — `ImportFileKind`, `DataFormat`, `CsvImportOptions`, `CsvImportDefaults`, `FileProbe`, `RawCell`, `SampledData`, `InferredColumn`.
- `crates/manta-app/src/import/detect.rs` — `probe_file`, `detect_delimiter`, `strip_bom`, `read_sql_preview`.
- `crates/manta-app/src/import/tabular.rs` — `sample_file` (200-row sample), `TabularStream` (streaming rows), `CountingBomReader`, JSON array and JSONL iterators.
- `crates/manta-app/src/import/xlsx.rs` — `read_first_sheet` (calamine; first worksheet only).
- `crates/manta-app/src/import/infer.rs` — `infer_columns`, `sanitize_table_name`, `build_create_table_sql` (through `schema_edit`).
- `crates/manta-app/src/import/coerce.rs` — `coerce_cell(raw, target_col, null_empty, trim)`.
- `crates/manta-app/src/import/sql_split.rs` — `SqlStatementStream`, `check_statement_scope`.
- `crates/manta-app/src/import/failed_writer.rs` — `FailedRowsFile`, `SqlErrorLogFile`.
- `crates/manta-app/src/import/dialog.rs` — GPUI-free `ImportDataModel`, `ImportSqlModel`, `TargetMode`, `ColumnMapping`.
- `crates/manta-app/src/import/run.rs` — `run_data_import`, `run_sql_import`, `ImportProgress`, request and result types.
- `crates/manta-app/src/views/import_dialog.rs` — `ImportDialog`, which emits `ImportDialogEvent::{Confirmed, ChangeFile, Cancelled}`.
- `crates/manta-app/src/views/import_sql_dialog.rs` — `ImportSqlDialog`, which emits `ImportSqlDialogEvent`.
- `crates/manta-app/src/views/import_status.rs` — `ImportWorktreeState`, `ImportRetry`, `FailedArtifact`, `render_strip`, `render_toast`.
- `crates/manta-app/src/panes/mod.rs` — `start_import_picker`, `start_import_from_path`, `open_import_data_modal`, `open_import_sql_modal`. It spawns the runners and tracks `imports` keyed by `WorktreeKey`.

Export:
- `crates/manta-app/src/export/options.rs` — `ExportFormat`, `Delimiter`, `CsvOptions`, `JsonOptions`, `SqlOptions`, `ExportSettings`, `EXPORT_BATCH` (1000).
- `crates/manta-app/src/export/dialog.rs` — `ExportDialogModel`, `ExportOrigin` (`Table` | `Query` | `Keys`), `RowsChoice` (`All` | `Loaded`), label helpers (`thousands`, `size_label`, …).
- `crates/manta-app/src/export/writer.rs` — the `RowWriter` enum dispatch (`begin`/`rows`/`finish`) and `preview`.
- `crates/manta-app/src/export/csv.rs`, `json.rs`, `sql.rs` — streaming writers.
- `crates/manta-app/src/export/extra.rs` — `MarkdownWriter`, `HtmlWriter`, `XmlWriter`, `XlsxWriter` (`zip`), `ParquetWriter` (via `manta_drivers::duckdb::write_parquet_bytes`).
- `crates/manta-app/src/export/value_text.rs` — `sql_literal`, `is_exact_number_type`, `unique_names`, `hex`. Also used by transfer and rewind.
- `crates/manta-app/src/export/run.rs` — `run_export`, `write_loaded`, `ExportProgress`, `ExportSummary`, `ExportError`, `PartFile`.
- `crates/manta-app/src/views/export_controller.rs` — `ExportController<V>` (one per Table, Query, result or KeyValue tab), `ExportSource`.
- `crates/manta-app/src/views/export_dialog.rs` — `ExportDialog` (format chips, options, live preview).
- `crates/manta-app/src/views/export_status.rs` — `ExportState`, progress strip, toast.

Bundles:
- `crates/manta-app/src/manta_bundle.rs` — `export_plain_manta`, `export_encrypted_manta`, `import_manta_str`, `is_encrypted_manta`, `classify_bundle_duplicates`, `strip_secret_refs`, `sync_linked_connection_folder`.
- `crates/manta-app/src/views/manta_bundle_dialog.rs` — `MantaBundleDialog` with tabs `BundleTab::{Export, Import, LinkedFolders}`.

## Core types & functions
- `probe_file(path, allow_sql) -> FileProbe` — the extension decides the kind. `.csv` sniffs the delimiter from the first 64 KiB. `.json` checks the first char (`[` = array, `{` = JSONL). SQL is allowed only at database level.
- `TabularStream::open(path, format, csv_opts, source_columns, bytes_read)` — an iterator of `Result<ParsedRow, RowParseError>`. Both keep `raw_fields` for the failed-rows CSV.
- `infer_columns(engine, sample)` — merges per-cell kinds (Bool/Int/Float/Date/Timestamp/Json/Text) to a dialect type via `dialect_type`. Every column is nullable.
- `coerce_cell` — maps a `RawCell` to a driver `Value` by target type family (`TargetKind`: Bool, Int, Float, ExactNumeric (kept as text), Json, Bytes (hex), Text). `null_empty` turns `""` into NULL. `trim` trims text.
- `ImportDataModel` — `validation_error`, `can_submit`, `build_request -> DataImportRequest`, `mapping_key` (`"<db>::<table>"`), `saved_mapping_snapshot`, `apply_saved_mapping`, `unmapped_not_null_warnings`, `ddl_preview`, `prod_confirm_target`.
- `DataImportRequest` — `create_table_sql: Option<String>`, `target_table`, `mapped_columns: Vec<(src_idx, ColumnInfo)>`, `single_transaction`, `on_error: RowErrorPolicy` (`Skip` | `Rollback` | `StopKeep`, from `manta_core::driver`).
- `SqlImportRequest` — `gzip`, `engine`, `single_transaction`, `continue_on_error`.
- `run_data_import(driver, access, database, req, progress, cancel)` → `driver.import_rows(db, RowImportPlan, batch_rx, prog_tx)`.
- `run_sql_import(...)` → `driver.import_sql(...)`.
- `ImportSuccessKind::{Rows, Sql}`; `ImportFailure { cancelled, at_label, reason, rolled_back }`.
- `RowWriter` — variants `Csv`, `Json`, `Sql`, `Xlsx`, `Markdown`, `Html`, `Xml`, `Parquet`.
- `ExportDialogModel::{source, writer(ddl), create_table_ddl, suggested_file_name, can_export, rows_section, retry_from}`.
- `run_export(driver, database, ReadSource, RowWriter, path, ExportProgress)`, `write_loaded(columns, rows, writer, path, cancel)`.

## How it works
Data import:
1. The file picker calls `probe_file`, then `sample_file` (200 rows), then `ImportDialog`.
2. The dialog auto-matches columns by normalized name or restores a saved mapping. In New-table mode it shows `infer_columns` + `build_create_table_sql` as the DDL preview.
3. `build_request` checks: target selected, at least one column mapped, no target mapped twice, new table name free with typed columns, and the typed DB name for Prod.
4. In `run_data_import`, a producer in `spawn_blocking` reads `TabularStream`. It coerces each mapped cell and sends batches of 500 rows (`SEND_BATCH_ROWS`) over an mpsc channel to `driver.import_rows`.
5. Parse or coerce errors follow `on_error`:
   - `Skip`: write the row to `FailedRowsFile` and continue.
   - `Rollback`: abort the import.
   - `StopKeep`: flush the current batch, send `Finish`, and stop.
6. A collector task reads the driver's `RowImportProgress`. It counts inserted rows and writes rejected rows to the failed CSV, using their original raw fields from the `inflight_raw` map (only for `Skip`).
7. The result becomes `ImportWorktreeState`. The status strip and toast offer "Save failed rows…" (`FailedRowsFile::save_to`) and Retry (`ImportRetry`).

SQL import:
1. `SqlStatementStream` splits the file line by line. It handles quotes, comments, PG dollar-quoting, nested PG block comments, MySQL `DELIMITER` and `/*!…*/`. `.sql.gz` is decompressed with `GzDecoder`.
2. Every statement goes through `check_statement_scope`. It blocks `\c`/`\connect`, `ATTACH`, `USE <other db>`, and `COPY … FROM stdin`, and the import aborts.
3. The driver's `import_sql` executes the statements. Failures are logged to `SqlErrorLogFile` when `continue_on_error`.

Export:
1. The host tab builds an `ExportSource`. `ExportController::open` shows `ExportDialog`, which shows a live `preview` of the first loaded rows.
2. Choosing a path (`choose_path`) leads to `start`:
   - `RowsChoice::All` calls `run_export`, which streams `driver.stream_read(source, 1000)` through a channel of capacity 4 into a blocking `drain` loop.
   - `RowsChoice::Loaded` calls `write_loaded`, which writes the in-memory rows and shows indeterminate progress.
3. `PartFile` writes `.<name>.<pid>-<n>.part` next to the target. `commit` flushes, fsyncs, checks cancel, then renames over the target. On drop without commit, the part file is removed.
4. SQL INSERT with "Create table" (Table origin only) prepends `reconstruct_ddl` of the source structure, renamed to the user's target table.
5. A key-value source (`ExportOrigin::Keys`) exports every key that matches the pattern, of every type and in no order: the type filter of the key list does not limit it. The dialog shows the pattern and notes (`keys_section`) in place of the preview and the Rows choice, because a scan gives no exact count. The notes say that keys that expire during the export are left out (the driver does not report how many), that a type Manta cannot read has only its name as the value (`<vectorset>`), and how bytes that are not text are written. SQL is not offered, because the engine has no `spec().sql`.

Bundles:
1. Plain export (`manta-bundle-v1`) is pretty JSON `{format, version, exported_at_ms, connections:[{config}]}`. `strip_secret_refs` removes the `secret_ref` keychain references.
2. Encrypted export (`manta-encrypted-v1`, Pro only) is an envelope `{format, kdf:"pbkdf2-hmac-sha256", iterations:100000, salt_hex, payload_hex}`. The payload is the plain bundle plus secrets, sealed with `RewindKey::seal` (AES-256-GCM).
3. Import uses `is_encrypted_manta` to decide whether to ask for a passphrase. `import_manta_str` decrypts or parses. `classify_bundle_duplicates` matches by id or by (engine, case-insensitive name). Duplicates are skipped, or overwritten while keeping the local secret refs.
4. Linked folders (Pro only) live in `ui.json` `linked_connection_folders`. `sync_linked_connection_folder` runs at startup and on demand. It scans `*.manta` (top level + 1 level deep), skips encrypted files, and upserts without touching local keyring secrets.

## Persistence & config
- `<config_dir>/manta/ui.json` (`ui::prefs`) holds:
  - `export: ExportSettings` (format and options; the Rows choice is not saved).
  - `export_dir`.
  - `import_csv: CsvImportDefaults` (header, null_empty, trim; the delimiter is always auto-detected).
  - `import_mappings` (`"<db>::<table>"` → source→target map, capped at 100 entries).
  - `linked_connection_folders`.
- Failed-row and SQL error files go in `std::env::temp_dir()` as `manta-import-failed-<pid>-<seq>.csv` and a similar SQL log. They are deleted on `Drop`, so the user must "Save…" them before the toast is discarded.
- Export temp files are `.part` files next to the destination.

## Invariants & gotchas
- Import refuses `AccessMode::ReadOnly` inside the runner, not only in the UI.
- `rolled_back` in `ImportFailure` reflects `single_transaction`. Without a single transaction, rows already inserted stay.
- `StopKeep` keeps the rows already sent. `Rollback` relies on the driver transaction.
- The XLSX import loads the entire first sheet into memory (`read_first_sheet`). `XlsxWriter` and `ParquetWriter` buffer every row until `finish` (there is a `shortcut:` comment on `XlsxWriter`). Large exports in these formats use a lot of RAM.
- `check_statement_scope` is the only guard that keeps SQL imports inside the selected database. Keep it in the per-statement loop.
- `ExactNumeric` targets receive text to keep precision. Do not convert them to `f64`.
- When the `import_mappings` cap is hit, the alphabetically first key is evicted (it is a `BTreeMap`), not the oldest.
- Export writes `NULL`, NaN and Inf per dialect through `sql_literal`. MySQL text uses backslash escaping (`quote_text(t, mysql)`).
- `ExportDialogModel::writer` adds DDL only if the origin is a table and `settings.sql.create_table` is set, whatever the caller passes.
- Bundles: plain files never contain secrets. Encrypted import clamps `iterations` to at least 10 000. A wrong passphrase gives "Decryption failed — wrong passphrase or corrupted .manta file".
- Linked-folder sync preserves the local `id` and the `secret_ref`, `tls.client_key_secret_ref` and `ssh.secret_ref` values. New connections are saved with empty secrets.

## Tests
- Unit tests: `#[cfg(test)] mod tests` in most `src/import/*.rs` and `src/export/*.rs` files, and in `manta_bundle.rs`. Run: `cargo test -p manta-app --lib -- import:: export:: manta_bundle::`.
- Integration tests: `crates/manta-app/tests/import_e2e.rs` (SQLite):
  - 20k-row CSV into a new table.
  - Skip policy and the failed CSV.
  - `.sql.gz` import, including `ATTACH` being blocked.
  - Read-only block.
  - Raw fields kept for skipped rows past row 4000.
  Run: `cargo test -p manta-app --test import_e2e`.
- View test: `parquet_format_index_is_within_format_focus_bounds` in `src/views/export_dialog.rs`. Run: `cargo test -p manta-app --bin manta-app export_dialog`.

## Common changes
- New export format:
  1. Add an `ExportFormat` variant (serde snake_case).
  2. Write a writer with `begin`/`rows`/`finish`.
  3. Add a `RowWriter` arm in `writer.rs`.
  4. Add a match arm in `ExportDialogModel::writer` and the file extension in `suggested_file_name`.
  5. Add an entry to `FORMATS` in `export_dialog.rs` (update the array length).
- New import format:
  1. Add a `DataFormat` variant.
  2. Detect it in `probe_file`.
  3. Handle it in `sample_file` and `TabularStream::open` (`StreamKind`).
- New target type family: extend `target_kind` in `coerce.rs` and `dialect_type` in `infer.rs`.
- Block another cross-DB statement: add it to `check_statement_scope`, plus a `sql_split` test.
- New bundle field: `ConnectionConfig` serde drives the format. Adding a secret means updating `BundleSecrets` and its `From` impls, `strip_secret_refs`, and the merge logic in `sync_linked_connection_folder` and `MantaBundleDialog::run_import`.
