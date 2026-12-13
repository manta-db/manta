# Data Grid

The data grid is Manta's tabular viewer and editor. Two hosts render it through one set of helpers in `views/data_grid.rs`. The Table tab (`TableView`) shows a paged, sortable, filterable view of one table, and it stages inline edits, inserts and deletes until one atomic commit. The query result grid (`ResultGrid` / `ResultGridState`) is a read-only view of a `QueryResult`. The Query tab and standalone Result tabs both use it. The GPUI-free logic lives in `crates/manta-app/src/*.rs`: paging, sorting, row identity, cell parsing, copy formats, the filter compiler, scroll math, staged row ops, FK navigation, rich values and table prefs. The views in `src/views/` only call it.

## Key files
- `crates/manta-app/src/grid.rs`: GPUI-free core. Holds object refs, the WHERE policy check, sort cycling, paging labels, row identity (`RowIdentityMode`), edit/insert block reasons, cell parsing and preview, find/replace, column sizing constants, column layout resolution (pin, hide, order), selection stats, `CellKind`, and `reconstruct_ddl`.
- `crates/manta-app/src/grid_copy.rs`: clipboard formatters (`CopyFormat`) and the whole-result text view (`ResultTextMode`, `render_result_text`).
- `crates/manta-app/src/grid_filter.rs`: compiles visual filter rules to SQL (`compile_filter_sql`) and evaluates conditional highlights on the client (`CompiledHighlights`).
- `crates/manta-app/src/grid_scroll.rs`: wheel-notch detection, row-snapped glide, ease-out curve, axis lock.
- `crates/manta-app/src/row_ops.rs`: `StagedChanges` (drafts, deletes, cell edits), `GridSelection` (rectangular range), and `parse_new_cell_input`.
- `crates/manta-app/src/state.rs`: `StagedEdits`, the per-cell edit list inside `StagedChanges`.
- `crates/manta-app/src/rich_value.rs`: `RichKind` classification, PG array parse/format, JSON tree edits, image/hex helpers, and timezone-preserving temporal parse/format.
- `crates/manta-app/src/fk_nav.rs`: `FkTarget` jump/referencing targets, `origin_key` for query results, and peek state (`PeekSet`).
- `crates/manta-app/src/table_prefs.rs`: persisted per-table saved filters, highlight rules and column layout.
- `crates/manta-app/src/views/data_grid.rs`: shared rendering. Covers header/body cells, `frame_resolved` (virtualized rows, horizontal scroll, pinned zone, scrollbars), `WheelGlide`, range drag, `RowNumberGutter`, the `ColumnsPopover`, the quick-stats pill and the width probe.
- `crates/manta-app/src/views/tabular_grid.rs`: `TableView`, the Table tab (Data and Structure modes). Holds paging, edit and staging, commit, undo, find & replace, the inline picker, peeks and the inspector sync.
- `crates/manta-app/src/views/result_grid.rs`: `ResultGrid` (`new_compact` for approval previews, `new_tab` for Result tabs), plus `ResultGridState` and the `ResultGridHost` trait reused by `QueryView`.
- `crates/manta-app/src/views/filter_bar.rs`: `FilterBar`. A 32px pill strip with the visual builder, raw SQL mode, saved filters and the highlights popover.
- `crates/manta-app/src/views/cell_inspector.rs`: `CellInspector`, the right-dock inspector with `Cell` and `Row` tabs.
- `crates/manta-app/src/views/fk_peek.rs`: `peek_body` and `peek_popover_card`, shared by inline row-detail peeks and the Ctrl/Cmd+Enter popover.
- `crates/manta-app/src/views/inline_picker.rs`: the cell-anchored quick picker for Bool, Enum, Set, Date, Time and Timestamp. It is used by `TableView` and was not read in depth.

Note: `crates/manta-app/src/form.rs` is the **connection form** model (`ConnectionForm`, `PROFILES`). It is not part of the grid. The grid's "form view" is the `Row` tab of `CellInspector` (`InspectorTab::Row`), which edits one row vertically.

## Core types & functions
- `grid::PAGE_SIZE` (500). The runtime page size is `ui::prefs::PageSize` (`P100`/`P500`/`P1000`, default 500).
- `grid::object_ref` / `split_object_ref`: the driver object string. It is `schema.name` on PostgreSQL and a bare name on other engines.
- `grid::check_filter`: validates WHERE text as `SELECT * FROM <obj> WHERE <filter>` through `check_execution` with `ExecutionIntent::Read`.
- `grid::next_sort`: a header click cycles asc, desc, off. Shift (`add`) keeps the other keys.
- `grid::page_label`, `has_next_page`, `total_pages`, `thousands`.
- `grid::RowIdentityMode`: `PrimaryKey`, `UniqueIndex{name,columns}`, `SqliteRowId`, `PostgresCtid`, `AllColumnsLimitOne`.
- `grid::row_identity_mode`, `row_identity_key`, `key_columns`, `column_editable_for_mode`, `row_identity_notice`, `row_identity_tooltip`.
- `grid::edit_block_reason_for` / `edit_block_reason` / `insert_block_reason`: return `Some(reason)` for views, read-only connections, or tables with no identity.
- `grid::DUPLICATE_ORDINAL_COL` (`"__manta_dup__"`): the grid-only marker for identical keyless rows.
- `grid::parse_cell_input`: parses edit text back to the original `Value` variant. `Bytes` cannot be edited this way.
- `grid::edit_text`, `cell_preview` (200 chars), `find_cells`, `find_cells_visible`, `replace_ignore_case`.
- `grid::ResolvedColumns` / `resolve_columns`, `scroll_x_to_reveal_resolved`, `unhide_and_reveal_column`, `reorder_column_layout`, `nudge_column_order`.
- `grid::compute_selection_stats`, `SelectionStats`, `format_stats_pill`, `format_stats_tooltip`, `format_stats_clipboard`.
- `grid::visible_columns` / `ColumnSpan`: horizontal virtualization (the view plus one column on each side).
- `grid::cell_style_kind` returns `CellKind` (`Null`, `Number`, `Text`, `Staged`). `row_is_zebra`.
- `grid::reconstruct_ddl`: DDL rebuilt from `ObjectSchema` for the Structure view.
- `grid_copy::CopyFormat`: `Tsv`, `Csv`, `Json`, `Markdown`, `Xml`, `InList`, `SqlInsert`, `SqlUpdate`.
- `grid_copy::format_cell`, `format_rows`, `format_rows_with_col`, `format_selection`, `project_columns`, `range_in_col`, `format_draft_row`, `format_in_list`.
- `grid_copy::ResultTextMode` (`Grid`, `Json`, `Csv`, `Xml`) and `render_result_text`.
- `grid_filter::FilterCombinator` (`And`/`Or`), `FilterOp` (18 ops, `ALL`, `label`, `is_unary`, `is_range`), `FilterRule`.
- `grid_filter::compile_filter_sql`, `rule_chip_label`, `eval_value`.
- `grid_filter::HighlightRule`, `HighlightScope` (`Row`/`Cell`), `HighlightColor`, `CompiledHighlights::{compile, resolve}`.
- `grid_scroll::classify_lines` returns `WheelInput::{Notch, Direct}`. Also `notch_target`, `glide_offset` (`WHEEL_GLIDE_MS` = 110), and `AxisLock` (`AXIS_LOCK_MS` = 150).
- `row_ops::StagedChanges`: `edits`, `inserts: Vec<DraftRow>`, `deletes`. Methods: `add_empty_draft`, `add_duplicate_draft`, `set_draft_value`, `mark_deleted`, `mutations_with_limit`, `preview_sql_with_limit`, `take_snapshot`/`restore`, `discard`.
- `row_ops::GridSelection`: anchor/focus rectangle. Methods: `select_cell`, `extend_to`, `select_rows`, `select_all`, `columns(visible_order)`, `contains_cell`, `is_whole_rows`.
- `row_ops::parse_new_cell_input`: parses draft cell text by `data_type`.
- `state::StagedEdits::{stage, stage_against_original, get, as_slice, preview_sql}`.
- `rich_value::RichKind` (`Bool`, `Enum`, `Set`, `Date`, `Time`, `Timestamp`, `Json`, `Array`, `Binary`, `Number`, `Text`) and `classify_column`.
- `rich_value::parse_pg_array` / `format_pg_array`, `json_set_path` / `json_add_child` / `json_remove_path`, `detect_image_format`, `format_hex_dump`, `read_binary_file_capped`.
- `rich_value::parse_temporal` / `format_temporal` / `temporal_now` / `TzMode`.
- `fk_nav::FkTarget{object, table, filter, display}`, `keys_for_column`, `fk_target`, `referencing_target`, `origin_key`.
- `fk_nav::PeekState`, `PeekSet::{open, close, finish, clear}`.
- `table_prefs::TablePrefsHandle::{load, get, update, prune_connection, reset_all_column_layouts}`, `table_prefs_key`, `ColumnLayoutPrefs`, `SavedFilter`/`SavedFilterBody`.
- `views::cell_inspector::{CellInspector, InspectorSnapshot, InspectorTarget, InspectorTab, FieldState, RowFieldFilter, CellInspectorEvent}`.
- `views::filter_bar::{FilterBar, FilterBarEvent::{ApplySql, HighlightsChanged}}`.
- `views::tabular_grid::TableView`. Events: `OpenJump(FkTarget)`, `TableSchemaChanged`, `OpenImportData`, `OpenDataRewind`, `RequestInspectorToggle`, `RequestCompactDensity`.

## How it works
### Table tab vs query result grid
- `TableView` owns its paging state: `offset`, `sort`, `filter`, `page_size`, and `page: Option<Page>`. Each page is fetched with `driver.fetch_page(db, PageRequest{object, limit, offset, sort, filter, include_row_id})` on the tokio runtime. `load_page` aborts the previous `in_flight` fetch. It does nothing while `committing`.
- `include_row_id` is true when the resolved mode is `SqliteRowId` or `PostgresCtid`. Before the schema loads, it is true for every Sqlite or Postgres table.
- `ResultGridState` holds a fully loaded `QueryResult`. It has no paging and no editing. Its `col_prefs` live in memory only, and `on_new_result` resets them when the column-name signature changes. `ResultGridHost` lets `ResultGrid` and `QueryView` share selection, copy, find, columns popover, inspector (read-only, `InspectorTarget::ReadOnly`) and the text views (`ResultTextMode`).

### Rendering and virtual scrolling
1. `column_widths_with_metrics` samples `WIDTH_SAMPLE` (50) rows. `resolve_columns` then applies the prefs: unknown names are dropped and column 0 stays visible. Pinned width is capped at `PINNED_MAX_VIEWPORT_RATIO` (0.45) of the viewport, and `SCROLL_MIN_REMAINING_PX` (160) stays reserved for the scroll zone.
2. `data_grid::frame_resolved` draws the header plus two `uniform_list`s: pinned and scroll zones, each with its own `UniformListScrollHandle`. `wheel_driver` / `sync_vertical_offset` keep the two in vertical sync. A shared `ScrollHandle` scrolls the grid sideways, and `visible_columns` / `columns_in_view` limit which cells are built.
3. Wheel input goes through `grid_scroll`. Whole-line notches become row-snapped glides (`notch_target` + `glide_offset`). Trackpad deltas pass through as `Direct`. `AxisLock` stops diagonal jitter.
4. Range drags auto-scroll at the edges (`drag_autoscroll_delta`, `RangeDrag`). `cell_at_point` maps a pointer position to `(row, col)` through `BodyHitLayout`.

### Selection & copy
- `GridSelection` stores anchor and focus over loaded-row indices. Column membership uses display order (`visible_order`), so hidden and reordered columns are respected. Whole-row selection comes from the gutter, or from Ctrl/Cmd+A through `select_all`.
- In `TableView`, draft-row selection (`selected_draft`) and loaded-row `selection` exclude each other. `selected_cell: (GridRow, col)` is the active cell, where `GridRow` is `Draft(u64)` or `Loaded(usize)`.
- Copy calls `format_selection` / `format_rows_with_col`. TSV gets a header only for more than 1 row, and tabs and newlines inside values become spaces. CSV goes through `CsvWriter`. JSON is an object for 1 row and an array for more. Markdown is a GFM table. XML uses the export shape. `InList` uses the focused column. `SqlInsert` goes through `SqlWriter`. `SqlUpdate` builds its WHERE from PK columns, skips generated columns, and writes a placeholder comment when the table is keyless. The context-menu entries come from `full_copy_menu_entries`.
- `compute_selection_stats` feeds the quick-stats pill (numeric or categorical). In the Table tab, it includes staged values.

### Inline editing & staged row ops
1. `edit_block_reason_for` / `insert_block_reason` gate editing. Key columns (`key_columns(mode)`) are locked from inline edit.
2. `start_edit` / `finish_edit` collect the edit text and build a `PendingInlineEdit`. `apply_inline_edit_to_staged` then handles each kind:
   - A loaded row is parsed with `parse_cell_input(original, text)` and staged with `StagedEdits::stage_against_original`. Re-entering the original value unstages the cell.
   - A draft row is parsed with `parse_new_cell_input(data_type, text)` and stored with `set_draft_value`.
3. Rich kinds (`classify_column`) open `InlinePicker` (Bool, Enum, Set, Date, Time, Timestamp) or the inspector (Json, Array, Binary).
4. Row identity: `row_identity_key` builds the predicate for each row. Duplicate keyless rows get `DUPLICATE_ORDINAL_COL = n`. `without_duplicate_ordinal` strips it before SQL.
5. Every staging change pushes the previous `StagedChanges` onto `undo` (`record_undo`, `UNDO_LIMIT` = 100). Ctrl+Z calls `undo_staged`.
6. Commit (`handle_commit_staged` then `commit`):
   1. `plan_commit_staged` returns `Nothing`, `Blocked`, `ConfirmDeletes` or `CommitNow`. Any deletes open the delete-confirm dialog (`render_delete_commit_dialog`).
   2. `mutations_with_limit(uses_limit_one())` orders the work as Deletes, then Updates coalesced per row (`CellEdit.extra_sets`, deleted rows skipped), then Inserts.
   3. `driver.apply_mutations(db, object, &mutations)` runs them in one atomic driver transaction. The SQL is built by `manta_drivers::sql_util::build_{delete,edit,insert}_sql_in`.
   4. On success, `capture_commit_snapshot` is recorded in the `RewindStore` (Data Rewind), staging and undo are cleared, `unmatched_edits_warning` is checked, and the page reloads.
   5. On failure, staged changes stay for a retry.
7. `preview_sql_with_limit` renders display-only SQL lines with params as trailing comments. These lines are never executed.

### Filter bar
- `FilterBar` has `FilterMode::Visual` and `FilterMode::RawSql`. Visual rules compile through `compile_filter_sql`. Rules are joined left to right. After an OR, a following AND wraps the prefix as `(prefix) AND pred`, so OR binds before a later AND. MongoDB and Redis return `Err`.
- Both modes then pass through `check_filter` (`validate_sql`). The bar emits `FilterBarEvent::ApplySql(Option<String>)`. `TableView` sets `filter`, resets `offset` to 0 and reloads.
- Highlights are evaluated on the client only (`eval_value`, regex capped by `REGEX_SIZE_LIMIT` = 1 MiB). `CompiledHighlights::resolve`: a cell rule beats a row rule, and the first matching rule wins. Changes emit `HighlightsChanged`, and saving is debounced (`HIGHLIGHT_SAVE_DEBOUNCE` = 250 ms).

### Inspector, form (Row tab), FK navigation
- `TableView::build_inspector_snapshot` pushes an `InspectorSnapshot` into `CellInspector`: fields as `(ColumnInfo, FieldState, staged)`, locked keys, block reasons, peek states, and `referencing`. The inspector replies with `CellInspectorEvent`s (`StageValue`, `ClearDraftField`, `RevertCell`, `DuplicateRow`, `CopyRow`, `ToggleDeleteRow`, `RemoveDraft`, `FollowFk`, `PeekFk`, `CommitStaged`, and others), which `TableView::handle_inspector_event` handles.
- `Cell` tab: Json (Tree and Raw views, edited with `json_set_path` and related helpers), PG Array, Binary (image preview when the bytes are at most `IMAGE_PREVIEW_MAX_BYTES` (10 MiB); hex dump in `HEX_CHUNK_BYTES` chunks; file load capped at `BINARY_LOAD_MAX_BYTES` (16 MiB)), enum/set/bool/temporal/number/text.
- `Row` tab: vertical per-field editing, filtered by `RowFieldFilter` (`All`, `Modified`, `NonNull`). Draft rows get DEFAULT/NULL controls (`FieldState::Default`).
- FK jump: `fk_target` builds a quoted, policy-checked `filter` and returns `None` for NULL key parts or a different database. `TableView` emits `OpenJump(FkTarget)`, and the shell opens a Table tab filtered by it.
- "Referenced by" uses `referencing_target` for child rows.
- For query results, `origin_key` maps a result column through `ColumnInfo.origin` to an FK. Every key component must be present, and for self-joins the nearest one is taken. `QueryView` emits `OpenJump`.
- Peek: `start_peek` fetches `limit: 1` with the target filter into `PeekSet` slots. A slot is a column index for inline Row-tab peeks, or `POPOVER_SLOT` (`usize::MAX`) for the Ctrl/Cmd+Enter popover (`peek_selected_cell`). `PeekSet::finish` drops stale generations. The popover closes when the scroll offset changes (`popover_scroll`).

## Persistence & config
- `<config_dir>/manta/table_prefs.json` (`default_table_prefs_path`). The root is `TablePrefsStore{version: 2, tables}`. Keys come from `table_prefs_key(connection_id, database, object)` and look like `"conn::db::object"`. Each `TablePrefs` holds `saved_filters` (`SavedFilterBody` tagged `kind`: `visual{rules}` / `raw_sql{sql}`), `highlight_rules`, and `columns` (`widths`, `pinned`, `hidden`, `order`).
- The handle is loaded once in `main.rs`. Each `update` persists synchronously. Writes are atomic: a `.json.tmp` file, then rename, with mode 0600 on unix, serialized by `write_lock`. A missing or corrupt file loads as an empty store, and older versions are bumped in place.
- `prune_connection` drops a connection's entries. `reset_all_column_layouts` clears only `columns`.
- Query result column layout is not persisted. `ResultTextMode` is per tab and not persisted. Staged changes and undo live only in memory.

## Invariants & gotchas
- Every WHERE text that reaches a driver must pass `check_filter`. This covers raw SQL, compiled visual rules and FK targets (`build_target` calls it). Do not bypass it.
- `DUPLICATE_ORDINAL_COL` must never reach SQL. `mutations_with_limit` strips it with `without_duplicate_ordinal`. Keep that call in any new mutation path.
- Ordering is part of the contract: deletes, then updates, then inserts. Edits on deleted rows are dropped. Tests assert this order (`mutations_and_preview_order_is_deletes_updates_inserts`).
- `limit_one` is set only for `AllColumnsLimitOne` (MySQL/MariaDB keyless).
- PostgreSQL `ctid` changes after an update. The page is reloaded after each commit, so stale ctids are never reused.
- Identifier matching is case-sensitive on Postgres and case-insensitive elsewhere. This applies in `row_identity_mode` and `build_target`.
- `take_snapshot` keeps `next_draft_id` monotonic. Do not reset it, or draft IDs will collide with undo snapshots.
- `TableView` ignores `ApplySql` and `load_page` while `committing`.
- `ResultGridState` resets column prefs when the column names change. A layout survives only re-runs with the same column names.
- `parse_cell_input` keeps the original variant (Int stays Int). Text and NULL originals always become `Text`.
- `form.rs` is unrelated to grid "form view". Do not put grid code there.

## Tests
- Unit tests sit in `#[cfg(test)] mod tests` inside `grid.rs`, `grid_copy.rs`, `grid_filter.rs`, `row_ops.rs`, `rich_value.rs`, `fk_nav.rs`, `table_prefs.rs`, `views/tabular_grid.rs`, `views/result_grid.rs`, `views/data_grid.rs`, `views/filter_bar.rs` and `views/cell_inspector.rs`.
- Integration tests in `crates/manta-app/tests/`:
  - `tabular_grid.rs`: sort, paging, edit blocking, cell parse, DDL, find.
  - `wide_grid_columns.rs`: prefs migration, `resolve_columns` caps, reorder, selection stats.
  - `staged_edits.rs`: `StagedEdits` and the filter policy.
  - `grid_scroll.rs`: scroll math.
  - `grid_sqlite.rs`: the end-to-end flow on in-memory SQLite (filter check, sorted page, stage, commit, reload).
- Run: `cargo test -p manta-app`, or narrow it, for example `cargo test -p manta-app --test wide_grid_columns` or `cargo test -p manta-app grid_filter`.

## Common changes
- **New copy format:** add a `CopyFormat` variant and handle it in `format_rows_with_col` and `format_selection`. Add it to `full_copy_menu_entries` (`tabular_grid.rs`) and `build_copy_dropdown` / the context menus (`result_grid.rs`). Add a test in `grid_copy.rs`.
- **New filter operator:** add it to `FilterOp` and `FilterOp::ALL` (update the array length), `label`, `is_unary`/`is_range`, `compile_rule` (all dialects) and `eval_value`. Extend `compile_all_18_ops_postgres_mysql_sqlite`.
- **New rich kind:** add it to `RichKind`, detect it in `classify_column`, render it in `data_grid::rich_cell_value`, and edit it in `CellInspector` (and `InlinePicker` if quick-pickable). Add a label in `rich_kind_label`.
- **New row-identity strategy:** add a `RowIdentityMode` variant. Update `row_identity_mode`, `row_identity_key`, `key_columns`, notice and tooltip, and the `include_row_id` logic in `TableView::load_page`. The driver must support the key column.
- **New per-table pref:** add a `#[serde(default)]` field to `TablePrefs` or `ColumnLayoutPrefs`. Bump `TABLE_PREFS_VERSION` only if old data needs migration in `TablePrefsStore::load`.
- **New grid action:** add a GPUI action and bind it in the `TableView`/`ResultGrid` key context. Put pure logic in a GPUI-free module so it can be unit-tested.
