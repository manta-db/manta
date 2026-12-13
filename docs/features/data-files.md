# Data Files

Data Files mode opens a local CSV, TSV, JSON (array), JSONL/NDJSON or XLSX file in a grid without a database connection. In this mode you can:
- filter rows
- run DuckDB SQL over the loaded rows
- find & replace text
- remove exact duplicate rows
- view per-column statistics
- save back in place or with "save as"
- hand the data to the import flow of a writable connection

XLSX opens read-only. **Parquet is not supported:** `DataFileDoc::open` accepts only what `import::detect::probe_file` classifies as `ImportFileKind::Data(DataFormat)`, which is `Csv`, `Tsv`, `JsonArray`, `JsonLines` or `Xlsx`.

## Key files
- `crates/manta-app/src/data_file.rs`: GPUI-free `DataFileDoc`. Handles open, filter, view projection, find & replace, dedup, column stats and atomic save.
- `crates/manta-app/src/views/data_file_view.rs`: the `DataFileView` entity. Holds the toolbar, filter input, DuckDB SQL box, replace bar, stats panel, discard confirmation, save/save-as, and the import-to-connection menu. It renders through the shared `data_grid` helpers.
- `crates/manta-app/src/panes/mod.rs`: wiring in the shell.
  - `open_data_file_picker` (action `AppAction::OpenDataFile`, also reachable from the sidebar and `connection_hub`)
  - `open_initial_data_file_if_requested` (launch target)
  - `open_data_file_doc` (creates the view and subscribes to `DataFileEvent`)
- `crates/manta-app/src/deep_link.rs`: `classify_file_path` maps `csv|tsv|json|jsonl|ndjson|xlsx` to `LaunchTarget::OpenDataFile{path}`.
- `crates/manta-app/src/import/`: `probe_file` (format and delimiter detection), `sample_file` (row reading), `DataFormat`, `RawCell`, `CsvImportOptions`.
- `crates/manta-app/src/export/`: `CsvWriter`, `JsonWriter`, `CsvOptions`, `JsonOptions`, `Delimiter`, used for saving.
- `crates/manta-drivers` `duckdb::query_tabular_with_duckdb`: SQL over the in-memory rows.

## Core types & functions
- `data_file::MAX_DATA_FILE_ROWS` (100,000): the load cap.
- `data_file::DataFileDoc{path, file_name, format, delimiter, read_only, dirty, result: QueryResult}`.
- `DataFileDoc::open(path)`: probes the file, samples `MAX + 1` rows to detect truncation, and builds columns with an empty `data_type`, all nullable.
- `DataFileDoc::filtered_indices(query)`: case-insensitive substring match over all cells. `column:term` scopes the match to one column, but only when the column name exists; otherwise the whole query is matched as plain text.
- `DataFileDoc::view_for_indices(indices)`: returns a `QueryResult` with only those rows.
- `DataFileDoc::find_and_replace(find, replace, col)`: case-sensitive `str::replace`. It skips NULL, turns every changed cell into `Value::Text`, and returns the count.
- `DataFileDoc::deduplicate_rows()`: keeps the first occurrence. The row key is each cell's text, with NULL encoded as `"\0NULL"`.
- `DataFileDoc::column_stats(col)` returns `ColumnStats{total_rows, null_count, distinct_count, numeric_count, min/max/sum/avg_num, top_values}`. It uses `chart::value_as_f64`.
- `DataFileDoc::format_from_save_path(path)`: `tsv` gives Tsv/Tab, `jsonl|ndjson` gives JsonLines, `json` gives JsonArray, and anything else gives Csv/Comma.
- `DataFileDoc::save()`: writes in place with the original format. It fails when `read_only` or `result.truncated` is set.
- `DataFileDoc::save_as(path)`: writes all loaded rows, re-targets the doc (path, format, delimiter), and clears `read_only`, `dirty` and `truncated`.
- `DataFileDoc::save_rows_to_path(path, format, delimiter, result)`: writes to `<path>.manta-tmp`, calls `sync_all`, then renames. The temp file is removed on error. Xlsx returns `Err`.
- `views::data_file_view::DataFileEvent::{Closed, ImportToConnection{connection_id, path}}`.
- `DataFileView::{new, is_dirty, prompt_discard}`.
- Private `DataFileView` methods: `refresh_filtered`, `run_sql_query`, `reset_sql_view`, `import_to_connection`, `run_replace`, `run_dedup`, `save_doc`, `save_as_prompt(filtered_only)`, `request_close`.

## How it works
1. **Open.**
   1. A picker prompt ("Open Data File (CSV, TSV, JSON, JSONL, XLSX)") or a launch path reaches `DataFileDoc::open` on the background executor.
   2. On error, the shell sets `agent_error = "Could not open data file: …"`. SQL files are rejected with a message that points to Query tabs.
2. **Mount.** `open_data_file_doc` lists non-read-only connections as `(id, name, engine)` and builds `DataFileView::new(doc, conns, …)`. The shell holds the view in `data_file_view` (one at a time) and subscribes to `DataFileEvent`.
3. **Load parameters.** TSV forces a Tab delimiter. Other formats use the delimiter that `probe_file` detected. `CsvImportOptions{has_header: true, null_empty: true, trim: false}`: empty CSV fields load as NULL. `RawCell` maps to `Value` one-to-one (`raw_cell_to_value`).
4. **Display.** `filtered: QueryResult` is what the grid renders. `refresh_filtered` recomputes it from `filter_input` through `filtered_indices` and `view_for_indices`, then re-samples column widths. Scrolling uses the shared `uniform_list`, `ScrollHandle` and `WheelGlide` from `views/data_grid.rs`.
5. **DuckDB SQL.**
   1. `run_sql_query` clones the columns and rows and runs `query_tabular_with_duckdb(cols, rows, sql, Some(MAX_DATA_FILE_ROWS))` on the background executor.
   2. A `sql_gen` counter drops results from superseded runs.
   3. On success, `filtered` becomes the SQL result, `sql_active` is set, and the status shows the row count and ms.
   4. `reset_sql_view` goes back to the text filter.
   5. SQL never changes `doc`.
6. **Edit operations.** `run_replace` (optionally scoped to `replace_col`) and `run_dedup` change `doc.result`, set `dirty`, and refresh. Both return `Err` for read-only XLSX.
7. **Save.**
   - `save_doc` calls `doc.save()`.
   - `save_as_prompt(false)` prompts for a path. The default name is the file name, or `<stem>.csv` when read-only. A missing extension becomes `.csv`. Then it calls `doc.save_as`.
   - `save_as_prompt(true)` exports a snapshot of the current `filtered` rows as `<stem>_filtered.csv` through `save_rows_to_path`. It leaves `doc.path` and `dirty` unchanged.
   - The parent directory is saved to `ui_prefs.export_dir`.
8. **Import to connection.**
   1. `import_to_connection` passes the original file path when the doc is clean and no SQL view is active.
   2. Otherwise it first writes a temp CSV (`$TMP/manta-import-<stem>-<uuid>.csv`). The rows are the SQL result when `sql_active`, otherwise the full doc.
   3. It emits `ImportToConnection`.
   4. The shell picks the database: the connection's `default_database`, else `main` (SQLite/DuckDB), else `postgres`. If none applies, it lists databases.
   5. Then it calls `start_import_from_path`, which is the regular import dialog flow.
9. **Close.** `request_close` sets `confirm_discard` when `dirty`. Otherwise it emits `Closed`, and the shell drops `data_file_view`.

## Persistence & config
- The only persisted state is the source file itself (on save) and `ui_prefs.export_dir` (the save-as folder).
- Filters, the SQL text, the stats column and replace inputs live only in the view.
- Temp import CSVs in the system temp directory are not deleted by this code. (Not verified whether the import flow removes them.)

## Invariants & gotchas
- In-place save is **blocked when the file was truncated** at 100,000 rows. Saving would silently drop rows. Keep this guard. `save_as` deliberately clears `truncated`, which means the user accepts writing only the loaded rows.
- XLSX is read-only throughout: `find_and_replace`, `deduplicate_rows`, `save` and `save_rows_to_path` all refuse it. "Save as" to csv/tsv/json converts it and clears `read_only`.
- Columns have an empty `data_type`. Grid code that relies on `data_type` (rich kinds, editing) sees untyped columns. Values keep the `RawCell` variant from the reader.
- `find_and_replace` is case-sensitive and turns non-text values (Int, Float, Bool, Json) into `Text` when they match. Saving can therefore change JSON output types.
- Writes go to `<path>.manta-tmp` (`with_extension`, so the original extension is replaced). The rename is atomic on the same filesystem.
- `DataFileView.status: Option<(bool, String)>` uses `true` = success. This is the opposite of the chart and map panels.
- The shell holds only one `data_file_view`. Opening another file replaces it. (Not verified whether a dirty doc is prompted first; check `open_data_file_doc` callers before relying on it.)
- SQL runs on a clone of all rows on every execution. That is O(rows) memory per run, up to 100,000 rows.

## Tests
- Unit tests in `data_file.rs`:
  - `csv_open_filter_replace_dedup_stats_and_save_roundtrip`
  - `jsonl_roundtrip_and_truncated_file_blocks_inplace_save`
  - `save_as_writes_full_rows_retargets_and_clears_truncated_and_dirty`
  - `save_filtered_copy_leaves_original_path_and_dirty_untouched`
- `views/data_file_view.rs` `header_fold_tests::header_folds_by_width` (toolbar folding by width).
- `crates/manta-app/tests/import_e2e.rs` covers the shared import path (not read in detail).
- Run: `cargo test -p manta-app data_file`.

## Common changes
- **New input format** (for example Parquet):
  1. Teach `import::detect::probe_file` and `import::tabular::sample_file` to return it as `ImportFileKind::Data(DataFormat::…)`.
  2. Decide whether it is writable. If not, set `read_only` in `DataFileDoc::open` the same way as Xlsx.
  3. Add a `save_rows_to_path` arm, or an `Err` arm.
  4. Extend `deep_link::classify_file_path` and the picker prompt text in `open_data_file_picker`.
- **New save format:** map its extension in `format_from_save_path` and add a writer arm in `save_rows_to_path`.
- **Raise the row cap:** change `MAX_DATA_FILE_ROWS`. It also caps DuckDB results through `run_sql_query`.
- **New doc operation:** add a GPUI-free method on `DataFileDoc` that sets `dirty` and refuses `read_only`. Call it from `DataFileView`, then call `refresh_filtered`. Add a unit test in `data_file.rs`.
