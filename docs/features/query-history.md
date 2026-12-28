# Query History

Every Run and Explain started in a Query tab, plus every Schema Editor DDL commit, is logged as one row in a local SQLite file (`history.db`). The History drawer in each Query tab lists the runs grouped by day. It can filter them, load a run back into the editor, re-run it in a new tab, copy it, and delete runs one at a time or by filter. A Pro-gated Insights tab groups runs by normalized SQL fingerprint. The logic (`history` module) is GPUI-free in the `manta_app` library crate. The GPUI entity `RunHistory` and the drawer view live in the `manta` binary crate.

## Key files

- `crates/manta-app/src/history/mod.rs` — domain types (`Source`, `Outcome`, `NewRun`, `Run`, `Filter`, `Scope`, `FilterChoices`, …), `rerun_start`, `explain_source`, drawer split math, `migrate_legacy`.
- `crates/manta-app/src/history/store.rs` — `HistoryStore`: the SQLite log (schema, insert, query, count, delete, prune, legacy import).
- `crates/manta-app/src/history/listing.rs` — `Listing` (loaded runs, day-header rows, selection, paging) and `Loads` (reload/page generations).
- `crates/manta-app/src/history/format.rs` — display strings: day labels, clock, durations, outcome text, previews, time-range start.
- `crates/manta-app/src/history/insights.rs` — fingerprinting (`normalize_sql`) and aggregate stats (`compute_insights`).
- `crates/manta-app/src/run_history.rs` — `RunHistory` GPUI entity shared by all Query tabs; does writes off the UI thread.
- `crates/manta-app/src/views/history_drawer.rs` — `HistoryDrawer` view (Runs / Insights tabs).
- `crates/manta-app/src/views/query_editor.rs` — records runs (`QueryView::record`), hosts the drawer (`show_drawer`, `toggle_history`).
- `crates/manta-app/src/panes/mod.rs` — opens the store at startup, migrates, prunes, creates `RunHistory`; records `Source::Schema` runs; Settings wires `set_retention_days`.
- `crates/manta-app/src/query_library.rs` — legacy `HistoryItem` / `RunOutcome` (pre-`history.db` format inside `queries.json`).

## Core types & functions

history/mod.rs
- `PAGE` (200) rows per page. `RETENTION_MS` (90 days) is the default used by `prune`. `RETENTION_RUNS` (10,000) is the maximum number of rows kept.
- `Source::{Query, Explain, ExplainAnalyze, Schema}` with `as_str()` / `parse()`, stored as `query|explain|explain_analyze|schema`.
- `Outcome::{Rows(u64), Affected(u64), Done, Plan, Error(String)}`. `Done` is a write of which nobody knows how much it changed.
- `NewRun` (to insert) / `Run` (read back, has `id`; `is_of(&WorktreeKey)`).
- `Scope::{Database(WorktreeKey), Connection(String), All}`; `ScopeKind` (drawer choice, `scope(key)`).
- `OutcomeFilter::{Any, Succeeded, Failed}`; `TimeRange::{All, LastHour, Today, Last7Days, Last4Weeks}`.
- `FilterChoices { scope, outcome, range, text }` -> `filter(key, now_ms, tz) -> Filter`.
- `Filter { scope, outcome, since_ms, words }`, `Filter::new(scope)`, `Filter::words_from(text)`.
- `explain_source(analyze, engine)` — `ExplainAnalyze` only where `explain::supports_analyze` (Postgres, MySQL).
- `TabStart::{Run, Explain, ExplainAnalyze, Name}`; `rerun_start(source, engine, sql) -> Option<TabStart>`.
- `DRAWER_MIN_PX`, `EDITOR_MIN_PX`, `DEFAULT_SHARE`, `share_at(pointer_y, body_top, body_height)`.
- `migrate_legacy(store, library, path) -> usize`.

history/store.rs
- `HistoryStore::open(path, now_ms)`, `is_persistent()`.
- `record(&NewRun) -> Option<i64>`, `record_many`.
- `query(filter, limit, offset)`, `count(filter)`.
- `delete(id)`, `delete_matching(filter)`, `forget_connection(id)`.
- `prune(now_ms)`, `prune_with_retention(now_ms, retention_ms)`.
- `import_legacy(entries)`, `legacy_imported()`.
- Private: `open_file`, `restrict`, `insert`, `read_run`, `where_clause`.

history/listing.rs
- `Item::{Day(String), Run(usize)}`; `LOAD_MORE_MARGIN` (20).
- `Listing`: `replace`, `append`, `runs`, `items`, `selected`, `selected_item`, `select`, `move_selection`, `item_of_run`, `run_at_item`, `remove`, `reload_limit(fresh)`, `is_exhausted`, `needs_more`.
- `Loads`: `begin_reload`, `finish_reload`, `begin_more`, `finish_more`.

history/format.rs
- `day_label` (`TODAY` / `YESTERDAY` / `Thu 26 Nov 2026`), `clock` (`14:32`), `full_time`.
- `fmt_duration` (`16 ms`, `<1 ms`), `clear_prompt`, `outcome_text`, `source_tag`, `place`.
- `preview` (one line, capped at `PREVIEW_CHARS` = 400), `since_ms(range, now_ms, tz)`.

history/insights.rs
- `InsightsWindow::{Last24h, Last7d (default), Last30d, AllTime}` (`duration_ms`, `fetch_since_ms` = now − 2×window).
- `InsightsSort::{Slowest (P95), TotalTime, MostErrors, MostFrequent}`.
- `normalize_sql(sql)` — strips comments, replaces string/number literals with `?`, collapses `IN (?, ?, …)` to `IN (?)`, normalizes whitespace, keeps quoted identifiers.
- `PeriodStats`, `QueryGroup` (`error_rate_pct`, `avg_ms_change_pct`), `QueryInsights { window, current, previous, groups }`.
- `percentile_p95`, `compute_insights(runs, window, sort, now_ms)`, `sort_groups`, `fmt_period_delta_pct` (`None` under 15%).

run_history.rs (`RunHistory`)
- `new(store, &UiPrefs)`, `store() -> Arc<HistoryStore>`, `revision()`.
- `record(NewRun)` does nothing while paused; otherwise it records and then prunes.
- `delete(id)`, `delete_matching(Filter)`, `forget_connection(id)`.
- `set_paused`, `remember_open`, `open_by_default`, `set_retention_days(HistoryRetentionDays)`.
- `set_connection_names`, `connection_name(&Run)`.

views/history_drawer.rs
- `HistoryDrawer::new(key, engine, history, ..)`, `show(focus, ..)`, `hide()`, `has_focus()`.
- `DrawerEvent::{Load(String), Close, OpenTab { sql, start }, Copied}` — consumed by `QueryView::show_drawer`.

## How it works

Recording:
1. `QueryView::run` / `execute_script_statements` / `explain` set `pending_record: PendingRecord { sql, source, at_ms, started }`. `sql` is the text as written, with `:params` unbound.
2. On completion, `QueryView::record(outcome, duration_ms)` builds a `NewRun`. `duration_ms` is the driver's `execution_time_ms` when present, else wall time since `started`. It then calls `RunHistory::record`.
3. Cancel records `Outcome::Error("Cancelled")`. A typed `EXPLAIN …` run through Run is `Source::Query`. Explain records `Outcome::Plan` or `Error`.
4. `RunHistory::write` runs `store.record` + `prune_with_retention(now, retention_ms)` on the background executor. It then bumps `revision` and `cx.notify()`s. Errors are only logged.
5. Schema Editor commits are recorded in `panes/mod.rs` with `Source::Schema`.
6. `Writer` (`views/keyvalue_writer.rs`) records as `Source::Query`:
   - a change of a key that the server applied, or whose result is unknown, for example `# HSET user:42 email <7 bytes>`: the names and sizes of `KvKeyChange::summary_lines` and no values or members;
   - each delete by pattern, also a stopped or failed one, for example `# Deleted 20,000 keys matching big:*`, with no key names;
   - a flush, for example `# Flushed db1, which had 9 keys`, also if its result is unknown, but not one that was refused.

   All of them are notes, not commands. `#` is no Redis command, so loading and running them again changes nothing. Without it, `RPUSH key <5 bytes>` would write that text.

Storage (`HistoryStore`):
- `insert` trims the SQL and skips it if blank. It also stores `sql_lower` for search. `outcome` is stored as `rows|affected|plan|error`, with `count` or `error` columns. `Done` is `affected` without a `count`, which an older Manta shows as "0 affected".
- `where_clause` builds the filters. Scope becomes `connection_id`/`database` equality. Outcome becomes `outcome <> 'error'` or `= 'error'`. The time range becomes `at_ms >= ?`. Each search word adds `sql_lower LIKE '%word%' ESCAPE '\'`, with `\ % _` escaped, so all words must match.
- `query` orders by `at_ms DESC, id DESC` and uses `LIMIT/OFFSET`.
- `prune_with_retention` first deletes rows older than the window, then everything beyond the newest `RETENTION_RUNS`.
- A `Mutex<Connection>` serializes access, so `&self` methods are safe from background threads.

Startup (`panes/mod.rs`): `QueryLibrary::load(queries.json)` -> `HistoryStore::open(history.db)` -> `migrate_legacy` -> `prune_with_retention(UiPrefs::history_retention_days)` -> `RunHistory::new`.

Drawer:
1. `QueryView::show_drawer` lazily creates one `HistoryDrawer` per tab and subscribes to `DrawerEvent`. `ToggleHistory` (Ctrl+Shift+H, Cmd+Y on macOS) toggles it via `QueryBottomState::toggle_history`. On a tab opened without a start action, the drawer opens when `RunHistory::open_by_default()` is true.
2. `show` sets `select_first` and calls `reload`. `reload` takes `Loads::begin_reload()` and rebuilds the `Filter` from `FilterChoices` with `chrono::Local` and the current time, so time ranges follow the clock. It runs `store.query(filter, limit, 0)` + `store.count` in the background, and on return keeps the result only if `finish_reload(generation)`.
3. `Listing::replace` builds day headers. The list keeps its scroll anchor (`run_at_item` / `item_of_run`) unless `select_first`.
4. Scrolling near the end calls `load_more`. `Loads::begin_more` refuses while a reload is pending. `Listing::append` adds the page without repeating a day header.
5. The drawer observes `RunHistory`. When `revision` changes and the drawer is visible, it reloads. A hidden drawer reloads on the next `show`.
6. Detail pane: a read-only SQL `EditorState` (`language("sql")`). Actions:
   - Load emits `DrawerEvent::Load`. `QueryView::load_history` replaces the editor text; Ctrl+Z undoes.
   - Open in new tab uses `open_selected` -> `rerun_start` (or `TabStart::Name`).
   - Copy is `CopyHistoryRun` (Ctrl/Cmd+C); Delete is `DeleteHistoryRun` (Delete, plus Cmd+Backspace on macOS). Enter is `ConfirmSelection`. These bindings use context `HISTORY_LIST`. Up/Down use context `HISTORY_DRAWER`.
   - Clear shown asks `clear_prompt(count)`, then calls `RunHistory::delete_matching(applied)`.
7. Insights tab (only when `is_pro(cx)`, otherwise `pro_gate_panel(ProFeature::QueryInsights)`): `reload_insights` queries up to `RETENTION_RUNS` rows since `fetch_since_ms` in the current scope. It runs `compute_insights` in the background, guarded by `insights_gen`.

## Persistence & config

- `<services.data_dir>/history.db` (module docs: `<data_dir>/manta/history.db`). SQLite, WAL mode (`-wal`/`-shm` siblings).
- Tables: `runs(id, connection_id, connection_name, database, source, sql, sql_lower, at_ms, duration_ms, outcome, count, error)`, indexes `runs_at`, `runs_db_at`, and `meta(key, value)`, which marks the legacy import.
- File is owner-only (`restrict`). If the file is unusable, it is renamed to `history.db.corrupt-<now_ms>`, the `-wal`/`-shm` files are removed, and a fresh file is created. If that also fails, the store is in-memory (`is_persistent() == false`).
- `ui.json` (`UiPrefs`): `history_paused`, `history_open`, `history_retention_days` (`HistoryRetentionDays::{D30, D90 (default), D365}`), set from the Settings page. Settings also shows the DB path (`SettingsPaths::history_db`).
- Legacy: before `history.db`, runs lived in `queries.json` `worktrees[].history` as `HistoryItem { sql, at_ms, duration_ms, outcome: RunOutcome }`, serialized as `{"kind":"rows","value":3}`. `migrate_legacy` imports them once, guarded by `legacy_imported()`. It then calls `QueryLibrary::clear_history` and rewrites `queries.json`. It skips the import if the store is in-memory.

## Invariants & gotchas

- History must never block or fail a run: `RunHistory::write` only logs errors, and recording happens after the result.
- Store the text as written, not the parameter-bound SQL (bound values may be sensitive and would defeat re-binding).
- `rerun_start` must never auto-run a write or a parameterized query: `Query`/`ExplainAnalyze` only auto-run when `QueryClassifier::classify(..).is_read_only()`; `Schema` never auto-runs.
- `open_selected` only works for runs of this tab's database (`run.is_of(&self.key)`).
- Paging uses `LIMIT/OFFSET` against the exact `applied` filter. Clear shown also uses `applied`, not the current text field. Keep them in sync.
- Never start a page load while a reload is pending (`Loads`); the page would be cut from the old list.
- Search uses `LIKE` on `sql_lower`. Escape wildcards if you change the query; the test `like_wildcards_are_literal` covers this.
- The `TimeRange::Today` start handles DST gaps (`since_ms`); tests cover a skipped local midnight.
- `connection_name` on a run is the name at run time; `RunHistory::connection_name` prefers the live name.
- Deleting a connection must call both `RunHistory::forget_connection` and `QueryLibrary::forget_connection`.

## Tests

- `history/mod.rs` (migration once, saved queries kept), `history/store.rs` (round trips, filters, LIKE escaping, paging, deletes, prune, corrupt file, owner-only perms, memory fallback), `history/listing.rs`, `history/format.rs`, `history/insights.rs`.
- `crates/manta-app/tests/query_runner.rs::query_bottom_tab_preserves_result_across_history_and_explain_switches` (bottom-tab state).
- Run: `cargo test -p manta-app --lib history` (all: `cargo test -p manta-app`).

## Common changes

- New `Source` kind: add the variant, `as_str`/`parse`, `format::source_tag`, and the `rerun_start` arm. Existing DB rows parse unknown strings as `Query` (`read_run`).
- New `Outcome`: update `insert` / `read_run` encoding, `format::outcome_text`, `OutcomeFilter` SQL in `where_clause`, and `QueryView::finish*`.
- New column: `CREATE TABLE IF NOT EXISTS` will not add it to existing files. Add an explicit migration in `open_file` (none exists today).
- New filter dimension: extend `FilterChoices` + `Filter`, `where_clause`, and the menus in `HistoryDrawer::render_filters`.
- Change retention options: `HistoryRetentionDays` in `ui/prefs.rs` (including `from_u64` for `ui.json` parsing).
