# EXPLAIN Plan

Explain shows a query's execution plan in the Query tab's Explain sub-tab. The plan is shown as a diagram of cards, an indented tree, the engine's raw output, or a Compare view against a baseline plan. `explain` wraps one read statement in the engine's EXPLAIN form and runs it through the read path only. It parses the answer into one `Plan` tree, rates each node's severity, and flags row misestimates. The logic (`explain` module) is GPUI-free in the `manta_app` library crate. The view (`PlanPanel`) lives in the `manta` binary crate.

## Key files

- `crates/manta-app/src/explain/mod.rs` — `PlanNode`, `Plan`, `Severity`, `Misestimate`, `strip_explain`, `supports_analyze`, `explain_sql`, `run_explain`, `parse_plan`, severity rating (`rate`), misestimate flags.
- `crates/manta-app/src/explain/parse.rs` — per-engine parsers (`parse_postgres`, `parse_mysql_tree`, `parse_sqlite`, `parse_tabular`), `raw_text`, `parse_nodes` dispatch.
- `crates/manta-app/src/explain/layout.rs` — card sizing, tidy-tree layout (`diagram`), zoom/fit/wheel/click math.
- `crates/manta-app/src/explain/format.rs` — number formatting and the four text lines of a card (`card_lines`).
- `crates/manta-app/src/explain/compare.rs` — `PlanSnapshot`, `PlanHistory` (baseline/pin), `compare_plans`, `MetricDelta`, `NodeDiff`, `format_comparison_text`.
- `crates/manta-app/src/explain/fixtures/*.json` — real PostgreSQL 16 `EXPLAIN (FORMAT JSON)` outputs used by tests.
- `crates/manta-app/src/views/plan_panel.rs` — `PlanPanel` UI (Diagram / Tree / Raw / Compare tabs, zoom, detail pane, copy).
- `crates/manta-app/src/views/query_editor.rs` — `QueryView::explain`, `show_plan`, `stash_plan_history`, typed-EXPLAIN detection in `finish`.

## Core types & functions

mod.rs
- `PlanNode { op, subject, cost, est_rows, actual_rows, loops, total_ms, self_ms, metrics, details, weight, severity, misestimate, children }`; `never_executed()` (measured with zero loops); `title()`.
- `Plan { roots, summary, planning_ms, execution_ms, analyzed, raw, table }`; `rows() -> Vec<PlanRow>` (depth-first, marks `hottest` = largest weight).
- `Severity::{Neutral, Low, Medium, High}`; thresholds `MEDIUM_SHARE` 0.10, `HIGH_SHARE` 0.30.
- `Misestimate { factor, under }`; `MISESTIMATE_FACTOR` = 10.
- `strip_explain(sql) -> Option<(&str, bool)>` — strips a typed EXPLAIN prefix. Handles `(…)` options, `QUERY PLAN`, `ANALYZE`, `VERBOSE|EXTENDED|PARTITIONS`, `FORMAT[=]x`. The bool is whether ANALYZE was requested; `ANALYZE false|off|0` means not requested.
- `supports_analyze(engine)` — from the engine's `ExplainDialect` (`explain::explain_dialect`, `crates/manta-app/src/explain/dialect.rs`): Postgres, MySQL, Trino, Presto, BigQuery and MongoDB.
- `explain_sql(engine, sql, analyze) -> Result<String, String>` — requires exactly one statement of `StatementKind::Read` (via `QueryClassifier`) and drops trailing `;`.
- `run_explain(driver, engine, access, database, sql, analyze)` — `explain_sql` -> `check_execution(.., ExecutionIntent::Read, explain)` -> `driver.execute_read(database, explain, None)` -> `parse_plan`.
- `parse_plan(engine, &QueryResult) -> Result<Plan, String>` — `parse::parse_nodes`, then `rate` + `flag_misestimates` per root; sets `raw` and `table` (only when >1 column).

layout.rs
- Constants: `CARD_H`, `CARD_MIN_W`/`CARD_MAX_W`, `H_GAP`, `V_GAP`, `PAD`, `ZOOM_MIN` 0.4, `ZOOM_MAX` 2.0, `ZOOM_STEP` 0.1, `AUTO_FIT_MIN` 0.6, `CARD_CHROME`, `CLICK_SLOP`, `PIXELS_PER_ZOOM_STEP`.
- `TextMetrics` / `DEFAULT_TEXT_METRICS`, `card_width`, `card_width_with`.
- `Placed { node, x, y, parent }`, `Diagram { boxes, width, height }`, `diagram(plan, card_w)`.
- `fit_zoom`, `is_click`, `WheelDelta`, `wheel_zoom_steps(carried, delta)`, `step_zoom`.

format.rs
- `fmt_rows` (`20,000`), `fmt_cost` (`2124.0`), `fmt_ms` (`6.80 ms` / `16.5 ms`), `fmt_share` (`41%`, capped at 100%).
- `CardLines { op, subject, numbers, time, share, badge }`, `card_lines(node)`.

compare.rs
- `NOISE_THRESHOLD` = 0.15.
- `PlanSnapshot::new(plan, engine, database, sql, at_ms)` (`captured_label` = local `HH:MM:SS` via `fmt_clock_hms`).
- `BaselineSlot { snapshot, pinned }`, `PlanHistory { current, baseline }` with `push`, `toggle_pin_current`, `toggle_pin_baseline`, `clear_baseline`, `is_current_pinned`, `has_baseline`, `waiting_for_next_run`.
- `DeltaVerdict`, `MetricUnit`, `MetricDelta` (`lower_is_better`, `count`, `fmt_before`, `fmt_after`, `badge`).
- `CompareWarning::{ModeMismatch { .. }, ContextChanged}` (`message()`).
- `NodeDiff::{Unchanged, MetricChanged, OpChanged { other_op, metric_delta }, Removed, Added}`, `ComparedRow`, `PlanComparison` (`notable_change_count`).
- `node_total_cost`, `compare_plans(baseline, current)`, `format_comparison_text(baseline, current, pinned, cmp)`.

views/plan_panel.rs
- `PlanTab::{Diagram, Tree, Raw, Compare}`, `PlanPanel::new(history, initial_tab, cx)`, `export_history() -> (PlanHistory, PlanTab)`, `has_focus`.
- `PlanCopied` event; `severity_color(palette, severity)`; `measured_card_width` (real font metrics).

## How it works

Per-engine EXPLAIN form (`explain_sql`):
- PostgreSQL: `EXPLAIN (FORMAT JSON)`, or `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` when analyzing.
- MySQL: `EXPLAIN FORMAT=TREE`, or `EXPLAIN ANALYZE`.
- SQLite: `EXPLAIN QUERY PLAN`. ANALYZE is ignored.
- Trino, Presto: `EXPLAIN`, or `EXPLAIN ANALYZE`.
- Druid, Pinot: `EXPLAIN PLAN FOR`.
- BigQuery: `DriverAdapter::explain_query`, a free `dryRun`, or the job's `queryPlan` stages when analyzing.
- MongoDB: `queryPlanner`, or `executionStats` when analyzing.
- All other SQL engines (MariaDB, etc.): plain `EXPLAIN`. ANALYZE is ignored. The key-value engines have no plans.

Parsing (`parse::parse_nodes`):
- Postgres -> `parse_postgres`. It reads the JSON text of the first cell (`[{"Plan": …, "Planning Time", "Execution Time"}]`). `analyzed` is true when `Actual Total Time` is present. The `build` step computes each node's own share:
  - It uses elapsed ms when analyzed, else `Total Cost`.
  - Under Gather, time is divided by the number of processes (per-process averages).
  - Children are capped by the parent's effective value (Limit, Merge Join and early-stopping Nested Loop).
  - Shares are normalised over the whole tree.
  - JSON fields not listed in `MODELLED` become `metrics` (`leftover_fields`, which drops empty/zero values).
- MySQL with a `select_type` column (classic EXPLAIN) -> `parse_tabular`.
- Other MySQL output -> `parse_mysql_tree`. It reads `-> op on subject  (cost=… rows=N) (actual time=a..b rows=r loops=l)` lines, 4 spaces of indent per level. Continuation lines go into `details`.
- SQLite -> `parse_sqlite`. It reads `id`/`parent`/`detail` columns; parent 0 is top level. It errors when the columns are missing.
- Anything else -> `parse_tabular`: one flat node per row, with `op = select_type · type`, `subject = table`, `est_rows = rows`, and `key`/`filtered` as metrics.
- `raw_text` returns a single cell as-is (JSON pretty-printed). Several cells become a tab-separated table with a header line.

Rating (`rate`):
- When a node has `weight`, its severity comes from the share thresholds.
- Postgres without weight -> `Neutral`.
- Other engines use heuristics, giving `Medium` when suspicious, else `Low`:
  - SQLite: `SCAN x` without ` USING `, or `USE TEMP B-TREE`.
  - Others: `TABLE SCAN`, `TEMPORARY`, op ending `· ALL`, or details with `USING TEMPORARY` / `USING FILESORT`.
- A lone single node with a weight is reset to `Neutral`.
- `flag_misestimates` sets `misestimate` when estimated and actual rows differ ≥10×. Never-executed nodes get no flag.

Query tab flow (`QueryView::explain(analyze)`, `ExplainQuery` Ctrl/Cmd+E, `ExplainAnalyzeQuery` Ctrl/Cmd+Shift+E):
1. `bound_text(QueryBottomTab::Explain)` takes the selection or the statement at the cursor and binds `:params`.
2. If the text already starts with EXPLAIN, `strip_explain` removes the prefix; a typed ANALYZE upgrades `analyze`.
3. `start_explain` bumps `generation` and calls `bottom.begin_explain()`; existing Results stay in memory. `pending_record` source is `history::explain_source(analyze, engine)`.
4. `run_explain` runs on the tokio runtime. On success it records `Outcome::Plan` and calls `show_plan(plan, sql)`, then `bottom.finish_explain(true)`. Errors show on the Explain tab.
5. A typed `EXPLAIN …` sent through Run (not Explain) runs as a normal read. If `parse_plan` succeeds on its result, `finish` also calls `show_plan` and auto-selects Explain (`QueryBottomState::finish_query(_, has_plan = true)`).

Plan history / Compare:
- `show_plan` first calls `stash_plan_history`, which copies `PlanHistory` + active `PlanTab` out of the old panel via `export_history`. It then pushes a new `PlanSnapshot` and creates a fresh `PlanPanel` with that history and tab. `start_run` / `start_explain` also stash before clearing `plan`.
- `PlanHistory::push`: the previous `current` becomes an unpinned baseline unless the baseline is pinned.
- `PlanPanel::new` falls back from `Compare` to `Diagram` when `!has_baseline()`. `recompute_comparison` caches `compare_plans`.
- `compare_plans` warnings: `ModeMismatch` when one plan is analyzed and the other is not; `ContextChanged` when the engine or database differs.
- `compare_plans` metrics:
  - `Execution` only when both plans are analyzed.
  - `Planning`, `Cost` and `Rows` when both plans have them.
  - `Nodes` as a count.
- Node pairing is a two-pass greedy 1-to-1 match:
  - Pass 1 matches exact `(op, subject)`, preferring the same depth.
  - Pass 2 matches the same `target_relation` with a different op (`OpChanged`).
  - Unpaired nodes become `Removed` / `Added`.
- Per-node metric (`node_primary_metric`): `self_ms`/`total_ms` when both analyzed, else cost, else est rows.

Panel UI: Diagram uses `diagram()` positions × zoom, cards tinted by `severity_color`, and curved connectors. Clicking a card selects it and shows `render_detail` (`DETAIL_W` 260). Dragging empty space pans. Ctrl+wheel zooms via `wheel_zoom_steps`. A new plan wider than the viewport auto-fits once (`apply_auto_fit`, never below `AUTO_FIT_MIN`). Tree is an indented list with conditions. Raw is a grid when `plan.table` is set, else monospace lines. Copy writes `plan.raw`, or `format_comparison_text` on Compare, and emits `PlanCopied`; the Query tab then shows "Plan copied".

## Persistence & config

- None on disk. `PlanHistory` and the active `PlanTab` live per Query tab in memory (`QueryView::plan_history`, `plan_tab`) and are lost when the tab closes.
- History records each Explain as a run with `Source::Explain` / `ExplainAnalyze` and `Outcome::Plan` (see query-history.md).

## Invariants & gotchas

- Explain must use the read path only: `run_explain` never falls back to `execute_write`. Analyze on PG/MySQL really executes the statement, so the single-read-statement check in `explain_sql` is the safety gate. Keep it.
- `supports_analyze` drives three things: the SQL form, the history `Source` (`explain_source`), and the UI's Analyze option (`header_controls`). Change all three together.
- Postgres weights are shares of the whole plan and must sum to ≤100%. The fixture tests (`limit_plan_shares_stay_within_the_whole`, `early_stopping_parent_caps_its_children`, `parallel_plan_counts_elapsed_time_not_process_time`) pin this behaviour.
- Never-executed nodes (`loops == 0`) must not get misestimate badges.
- `Plan::rows()` order is the index space used by `PlanPanel::selected` and by `diagram()` boxes. Keep both in the same depth-first order.
- `parse_plan` failures on a typed EXPLAIN are not errors: the result just shows as rows.
- Compare is meaningful only for like-for-like runs. Surface warnings instead of blocking the comparison.
- `strip_word` requires a word boundary, so `explained_view` is not stripped.

## Tests

- `explain/mod.rs` tests: per-engine wrapping, prefix stripping, tabular MySQL, severity, PG16 fixture tests (`include_str!("fixtures/pg16_*.json")`: `pg16_limit`, `pg16_gather`, `pg16_never`, `pg16_merge_join`).
- `explain/layout.rs`, `explain/format.rs`, `explain/compare.rs` unit tests.
- Integration: `crates/manta-app/tests/query_runner.rs::explain_reads_a_real_plan` and `typed_explain_reads_as_a_plan` (SQLite).
- Run: `cargo test -p manta-app --lib explain`; integration: `cargo test -p manta-app --test query_runner`.

## Common changes

- Support a new engine's structured plan: add an `explain_sql` arm, a parser in `parse.rs`, and dispatch in `parse_nodes`. Add heuristics in `rate` if the engine has no cost/time share. Add a captured fixture and a test.
- Enable ANALYZE for an engine: update `supports_analyze` and the `explain_sql` arm. Make sure the parser reads actual rows/time so `analyzed` is set.
- New card text: `format::card_lines`. If line widths change, update `card_width_with` so cards are not clipped.
- New compare metric: push a `MetricDelta::lower_is_better` in `compare_plans`, then verify `format_comparison_text` and `notable_change_count`.
- New panel tab: extend `PlanTab`, `render_tabs`, and the render match. `export_history` carries the tab across runs automatically.
