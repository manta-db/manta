# Query Editor

The Query tab is a SQL editor with a bottom pane (Results / Charts / Map / Explain / History). It runs the selection or the statement under the cursor through the shared execution policy (`manta_core::policy::check_execution`), binds `:name` parameters, offers context-aware completion, formats SQL, supports a small Vim mode, saves to the saved-query library or to `.sql` files, and records every run in the query history. The non-UI logic is GPUI-free in the `manta_app` library crate; the view lives in the `manta` binary crate (`src/main.rs` declares `mod library; mod run_history; mod views;`).

## Key files

- `crates/manta-app/src/query.rs` — run policy (`run_query*`, `run_script*`), run-target resolution, status summaries, simple keyword completion, bottom-pane state, `.sql` file reading.
- `crates/manta-app/src/sql_spans.rs` — span-aware statement splitter and cursor-to-statement lookup.
- `crates/manta-app/src/sql_complete.rs` — context-aware completion engine (aliases, CTEs, schema qualifiers, clause context).
- `crates/manta-app/src/redis_complete.rs` — table of the Redis commands, completion and highlighting of command lines.
- `crates/manta-app/src/sql_format.rs` — lossless, idempotent SQL formatter.
- `crates/manta-app/src/query_params.rs` — `:name` placeholder discovery and literal inlining.
- `crates/manta-app/src/query_library.rs` — saved queries per database (`queries.json`), `LibraryWriter`, legacy `RunOutcome`/`HistoryItem`.
- `crates/manta-app/src/library.rs` — binary-crate GPUI entity `Library` wrapping `QueryLibrary`, saves on every change.
- `crates/manta-app/src/vim.rs` — GPUI-free Vim state machine.
- `crates/manta-app/src/views/query_editor.rs` — `QueryView`, the Query tab UI and all wiring.
- `crates/manta-app/src/views/inline_picker.rs` — `InlinePicker`, cell quick-pickers for result/table grids (not the SQL editor itself; hosted by `views/tabular_grid.rs`).
- `crates/manta-app/src/ui/shortcuts.rs` — action types (`RunQuery`, `RunAllQueries`, `FormatQuery`, `ExplainQuery`, `ExplainAnalyzeQuery`, `SaveQuery`, `SaveQueryToFile`, `OpenSqlFile`, `ToggleHistory`) and key bindings under context `QUERY_VIEW`.

## Core types & functions

query.rs
- `QUERY_ROW_LIMIT` (1000) — default read row cap; `run_*_with_limit` clamps any limit to `1..=500_000`.
- `SQL_FILE_MAX_BYTES` (5 MiB) / `read_sql_file(path, max)` — reads UTF-8 `.sql`; errors on oversize (points to Import SQL File) or non-UTF-8.
- `QueryRun { write, result }` + `QueryRun::summary()` — `N rows · X ms[ · truncated at N]` or `N rows affected · X ms`.
- `run_query` / `run_query_with_limit(driver, engine, access, database, sql, row_limit)` — single statement through policy.
- `RunTarget::{Single, Script { raw, statements }}` / `resolve_run_target(engine, full_text, selection, cursor_byte)`.
- `run_target_text(...)` — selection if non-blank else statement at cursor (used by Explain).
- `run_text(text, selection)` — older helper: selection or whole text.
- `ScriptRun`, `ScriptResultEntry`, `ScriptRun::summary()`; `run_script` / `run_script_with_limit(..., statements, row_limit)`.
- `script_has_explicit_tx`, `script_has_non_tx_statement` — decide `wrap_tx` for `execute_script`.
- `exportable(engine, access, sql)` — only policy-accepted reads can be re-run by Export.
- `completion_names`, `completions(prefix, names)` — simple prefix completion (keywords then names); used by tests; the editor uses `sql_complete`.
- `QueryBottomTab::{Results, Charts, Map, Explain, History}`, `QueryBottomState` (`switch_tab`, `toggle_history`, `begin_query`, `finish_query`, `begin_explain`, `finish_explain`, `toggle_maximize`).
- `editor_share_at(pointer_y, body_top, body_height)` — splitter share clamped to `EDITOR_SHARE_MIN..=EDITOR_SHARE_MAX` (`ui/prefs.rs`).

sql_spans.rs
- `StatementSpan { index, start, end, line, sql }` — 1-based index/line, byte offsets into original text, trimmed SQL without delimiter.
- `split_statements_with_spans(engine, sql)`, `statement_at_cursor(engine, sql, cursor_byte)`.
- `pub(crate) strip_leading_comments`, `pub(crate) clamp_char_boundary`.
- `redis_lines(input)`, `pub(crate) is_redis_note(line)` — the lines of a Redis script, for the splitter, completion and highlighting. A line that starts with `#` or `//` is a note.

sql_complete.rs
- `CompletionSchema { engine, objects }` (`from_objects(engine, &[ObjectSchema])`), `CompletionObject`, `CompletionColumn`.
- `SuggestionKind::{Column, Table, View, Cte, Schema, Keyword, Function}`, `SqlSuggestion { label, kind, detail }`.
- `complete_sql(schema, full_sql, cursor_byte) -> Vec<SqlSuggestion>` (max `MAX_SUGGESTIONS` = 50).

redis_complete.rs
- `REDIS_COMMANDS: &[RedisCommand { name, args, summary, options }]` — every command that the classifier knows and the app runs. `args` is the syntax of `COMMAND DOCS`.
- `complete_redis(keys, text, offset) -> Vec<SqlSuggestion>`; `RedisCursor::at(text, offset)` gives the text to replace, the summary of a command and whether the menu opens by itself (`opens_menu`).
- `redis_tokens(line) -> Vec<(Range<usize>, RedisToken)>` — `RedisToken::{Command, Key, Option, Number, String}`.

sql_format.rs
- `format_sql(engine, input) -> String` — uppercase keywords, 2-space clause/subquery indent, blank line between statements; empty input -> empty string.

query_params.rs
- `Param { name, range }`, `find_params(engine, sql)`, `param_names(engine, sql)` (distinct, first-use order).
- `literal(engine, value)` — plain number as-is, `null` (any case) -> `NULL`, else quoted string (quotes doubled; backslashes doubled on MySQL/MariaDB).
- `bind_params(engine, sql, value_fn) -> Result<String, String>` — error `Set a value for :name` on missing/blank value.

query_library.rs
- `QueryLibrary` (`saved`, `saved_query`, `save_new`, `update_sql`, `delete_saved`, `forget_connection`, `legacy_history`, `clear_history`, `load`, `save`).
- `SavedQuery { id, name, sql, updated_ms }`; `LibraryWriter` (`stage`, `flush`).
- `RunOutcome::{Rows, Affected, Error}` and `HistoryItem` — legacy history format only, read once for migration (see query-history.md).

vim.rs
- `VimMode::{Normal, Insert, Visual}` (`badge()`), `VimState`, `VimOutcome { new_text, new_cursor, mode, consumed }`.
- `apply_vim_key(state, text, cursor_byte, key, shift)`, `byte_offset_to_line_utf16_col(text, byte)`.

views/query_editor.rs
- `QueryView` (`new`, `set_schema`, `set_connection`, `unlink`, `has_unsaved_text`, `is_running`, `header_controls`).
- `QuerySeed { draft, saved, schema, start, file }`, `QueryStores { library, history }`.
- Events emitted to the shell: `DraftChanged`, `LinkedSaved`, `OpenQueryTab { sql, start, file }`, `AskAgentSql`, `FileLinked`.
- `SqlCompletion` — `CompletionProvider` adapter over `complete_sql`, `complete_mql` and `complete_redis`, shares `SharedSchema = Rc<RefCell<CompletionSchema>>`.
- `RedisHighlight` — `DocumentRangeSemanticTokensProvider` over `redis_tokens`. `REDIS_TOKEN_TYPES` names the theme colours.
- `PendingRecord` — run/explain awaiting a history record.

views/inline_picker.rs
- `InlinePicker::new(column, kind, current, nullable, ...)`, `InlinePickerEvent::{Commit(Value), Cancel}`, `supports_inline_picker(RichKind)` (Bool, Enum, Set, Date, Time, Timestamp). `ENUM_SEARCH_THRESHOLD` = 8 enables a filter field.

## How it works

Run (`RunQuery`, Ctrl/Cmd+Enter):
1. `QueryView::run` returns early if `running.is_some()`.
2. `resolve_run_target` with editor value, selected text and cursor byte. Non-blank selection is split by `split_statements_with_spans`: 0 -> nothing, 1 -> `Single`, >1 -> `Script`. No selection -> `statement_at_cursor`.
3. `Single`: `bind_params` with values from the Parameters strip. Failure shows the error on Results and stops.
4. `start_run` bumps `generation`, clears result/plan/peeks, calls `bottom.begin_query()`. `PendingRecord` stores the text as written (placeholders, not bound values).
5. A task on the tokio runtime (`services.runtime`) gets the driver from `ConnectionManager::driver` and calls `run_query_with_limit` with `UiPrefs::query_row_limit`.
6. `run_query_with_limit` logic. Redis/MongoDB: classify via `manta_drivers::redis::is_read_only_redis_command` / `manta_drivers::mongodb::is_read_only_mql`. Reads use `execute_read`. Writes are refused under `AccessMode::ReadOnly`; Redis session and blocking commands (`session_block_reason`) then return `SessionSwitchBlocked`, which points to the DB CLI tab; else use `execute_write`. SQL engines: `check_execution(.., Read, ..)`; on Ok use `execute_read(.., Some(cap))`. `SessionSwitchBlocked` is returned as-is. Any other error retries as `Mutate`, then uses `execute_write`.
7. Back on the UI thread the result is dropped when `generation` changed. Otherwise `finish` records the history outcome, sets `status = summary()`, and loads origin schemas, chart and map. A typed `EXPLAIN …` is detected by `strip_explain`. When `parse_plan` succeeds on it, the result is shown as a plan and `result_is_explain = true`.
8. `cancel` aborts the `AbortHandle` (dropping the driver future cancels the query), bumps `generation`, records `Outcome::Error("Cancelled")`.

Run all (`RunAllQueries`) / multi-statement selection -> `execute_script_statements`:
- Binds each statement, then `run_script_with_limit`. Every statement is policy-checked before any runs.
- All reads: each runs via `execute_read`, with per-statement `export_sql`.
- Writes on Redis/MongoDB/ClickHouse/MsSql: sequential `run_query_with_limit`. Errors are wrapped as `Statement #N failed: …`; `Cancelled` is passed through unchanged.
- Other engines with writes: one `driver.execute_script(database, stmts, wrap_tx, cap)`. `wrap_tx = !script_has_explicit_tx && !script_has_non_tx_statement`.
- `finish_script` shows per-statement result tabs when `outcomes.len() >= 2` (`ScriptResultTab`, `default_script_result_tab`).

Highlighting: `EditorState::new(..).language("sql")` from `gpui-kit` (Tree-sitter, cargo feature `tree-sitter-sql`). `sql_spans` is for statement boundaries, not colouring. Redis has no grammar: `RedisHighlight` gives semantic tokens for the whole text, on the background executor, 100 ms after an edit. The editor paints them only on top of a highlighter, so `PlainText` is installed as one without colours.

Autocomplete: `SqlCompletion::completions` computes the word prefix left of the cursor and calls `complete_sql`. It maps results to LSP `CompletionItem`s with a `TextEdit` that replaces the prefix. Trigger: `.` or any word chars (`is_completion_trigger`). `complete_sql` steps:
1. Scope to the statement at the cursor. After a `;`, only text after the last `;` is used.
2. Return nothing when the cursor is inside a literal or comment.
3. Return nothing when there is no qualifier and the prefix is empty or starts with a digit.
4. Scan tokens and extract CTEs (`extract_ctes`) and table bindings with alias scopes (`extract_bindings`).
5. Branch on the qualifiers: `schema.table.` gives columns; `qual.` gives binding/CTE/table columns, then the schema's objects; unqualified uses `detect_clause_context`, which gives Table, Column or General tier ordering.
6. Sort by `(tier, match quality, insertion order)`, dedupe on `(lowercase label, kind)`, cap at 50.

Redis autocomplete (`ClassifierKind::RedisCli`) works on the current line:
1. `RedisCursor::at` splits the line with `scan_cli_args`, the tokenizer behind `parse_cli_args`. An accepted suggestion replaces the argument from its start to the cursor, and its closing quote if only that follows. Nothing is offered if the argument goes on after the cursor, or after its closing quote.
2. The first argument completes command names, the second one subcommands (`CONFIG …`).
3. For the others, `allowed_words` walks through `args` of the table and tells which words can stand there. `KEY_NAMES` are keys. `numkeys` counts the keys after it, and `STREAMS` is followed by as many keys as IDs. Highlighting uses the same function.
4. Key names come from the open key browsers of the same `WorktreeKey` (`KeyTabs`, weak handles that the shell shares) at that moment, at most 50 in byte order. Nothing is copied, and completion sends no command.
5. The menu selects its first row, and Enter and Tab accept it. So the first row at a typed key is the text as typed, and there is no menu if no other key fits. Never put another key first: `RENAME tmp user:1` and Enter would overwrite `user:10`.
6. The menu opens after any typed character. After a space it opens only if the command still needs an argument (`GET `, not `DEL a ` or `SET k v `) and nothing else follows on the line, so that Enter makes a new line. The options of `SET k v ` appear with their first letter. No shortcut opens the menu by hand: the editor has the action `ShowCompletions`, but no key is bound to it.

On Postgres, objects outside `public` are labelled `schema.name` (`unqualified_object_label`). The schema comes from `QuerySeed::schema` and is replaced via `QueryView::set_schema`.

Format (`FormatQuery`): `format_editor` formats the selection if non-blank (`editor.replace`), else the whole buffer (`replace_all`). It does nothing while running. It then re-syncs params and emits `DraftChanged`.

Parameters: on every `InputEvent::Change`, `sync_params` recomputes `param_names`. It adds an `InputState` per new name into `param_inputs`; old inputs are kept so values return. `render_params` draws the strip only when there are placeholders.

Vim: `vim_enabled` comes from `UiPrefs::vim_mode`; `toggle_vim_mode` persists it and resets `VimState`. `handle_vim_key` is called from the key-down handler. It ignores keys with ctrl/platform/alt/function and feeds the rest to `apply_vim_key`. When `consumed`, it applies `new_text` via `replace_all`, moves the cursor (`byte_offset_to_line_utf16_col` -> `Position`), and stops propagation. Supported keys:
- Normal motions: `h j k l 0 ^ $ w b e G`, `gg`.
- Normal edits: `dd cc yy dw cw x D C p P J o O`.
- Normal mode changes: `i a I A v`.
- Visual: motions, plus `d/x c y v` and `escape`.

Saved queries: `save` (`SaveQuery`) priority:
1. Confirm the open naming strip.
2. Write the linked `.sql` file (`write_file` via `atomic_write_bytes`).
3. `update_sql` on the linked saved query.
4. If the linked query was deleted meanwhile, open the naming strip (`start_naming`).

`confirm_name` uses `QueryLibrary::save_new` and emits `LinkedSaved`. All mutations go through `Library::change`, which applies the change, stages a snapshot in `LibraryWriter`, flushes on the background executor, and notifies.

`.sql` files: `open_file` prompts, then `read_sql_file(path, SQL_FILE_MAX_BYTES)` on the background executor. The file loads into this tab only when the tab is empty, has no saved query and no file; otherwise it emits `OpenQueryTab { file: Some(path) }`. `save_to_file` (`SaveQueryToFile`) prompts for a path in `UiPrefs::export_dir`, else Documents, else home.

Tab start: `QuerySeed::start: Option<TabStart>` runs deferred after creation (`Run`, `Explain`, `ExplainAnalyze`, `Name`). It is used by History "Run in new tab".

## Persistence & config

- Saved queries: `<services.data_dir>/queries.json`, created in `panes/mod.rs` (`QueryLibrary::load`, `Library::new`). The JSON is `{"worktrees":[{"connection_id","database","history"?,"saved":[SavedQuery]}]}`. `history` is legacy and skipped when empty.
- `QueryLibrary::save` is atomic (`queries.json.tmp` then rename) and uses mode `0o600` on Unix. On load, an unparsable file is renamed to `queries.json.corrupt-<now_ms>` and the library starts empty.
- Tab draft text: emitted as `DraftChanged`; the shell persists it (workspace state, outside this doc's scope).
- `UiPrefs` (`ui.json`): `vim_mode`, `editor_share`, `query_row_limit`, `history_open`, `export_dir`.

## Invariants & gotchas

- Never bypass `check_execution`. Run tries Read first and falls back to Mutate. `SessionSwitchBlocked` must not fall back.
- `run_script_with_limit` must pre-check all statements before executing any; a trailing write or `USE` must not run after earlier statements.
- History records the unbound text (placeholders). Execution and `shown_sql` (Export) use bound SQL.
- `generation` guards every async completion; bump it on every new run, explain and cancel.
- Byte offsets everywhere; use `clamp_char_boundary` before slicing. Vim/editor cursor conversion is UTF-16 columns.
- Lexers are duplicated per module (`sql_spans`, `sql_complete::scan_tokens`, `sql_format::tokenize`, `query_params::find_params`, `query::unquoted_keywords`). A quoting/comment rule change (PG `E''`, `$tag$`, nested `/* */`, MySQL `#`, backticks, `DELIMITER`) must be applied to each relevant one.
- There is one tokenizer for Redis, `scan_cli_args` in `manta_core::classifier::redis`. Do not write quoting rules for Redis anywhere else.
- `find_params` skips `::` casts and `word:` (e.g. array slices `a[1:n]`). `$tag$` is handled on Postgres and DuckDB only.
- `format_sql` must stay idempotent and preserve comments, `:params`, `::` casts and dollar bodies; tests assert this.
- `QueryLibrary::clear_history` also drops worktrees with no saved queries.
- `LibraryWriter::flush` holds the write lock while taking the latest snapshot. Do not write `QueryLibrary` directly from the UI thread.
- The inline picker belongs to grid cell editing (`TabularGrid`, `CellInspector` helpers), not to SQL text.

## Tests

- Unit tests (`#[cfg(test)] mod tests`) in `query.rs`, `sql_spans.rs`, `sql_complete.rs`, `redis_complete.rs`, `sql_format.rs`, `query_params.rs`, `query_library.rs`, `vim.rs`.
- Time of a completion over a full key browser: `cargo test --release -p manta-app --lib redis_complete -- --ignored --nocapture`.
- Binary-crate view tests: `views/query_editor.rs` (save-target dirtiness, header folding, status dedupe, script tab default) and `views/inline_picker.rs` (pure helpers).
- Integration: `crates/manta-app/tests/query_runner.rs` runs against a real SQLite file. It covers policy, selection, completions, explain, typed explain, script atomicity and `QueryBottomState`.
- Run: `cargo test -p manta-app` (CI: `cargo test --locked --lib --bins --tests -p manta-app`). Single file: `cargo test -p manta-app --test query_runner`; module: `cargo test -p manta-app --lib sql_complete`.

## Common changes

- New keyword for completion: add to `SQL_KEYWORDS` in `sql_complete.rs`. The separate list in `query.rs` only feeds `completions`.
- New Redis command: add it to a list in `classifier/redis.rs` and to `REDIS_COMMANDS`; a test compares both. Take `args` from `COMMAND DOCS`. If a key has a new name there, add it to `KEY_NAMES`, and compare with `COMMAND GETKEYS`.
- New formatter keyword: `is_sql_keyword` in `sql_format.rs`; if it takes `KW (`, add it to `space_before_lparen_keyword`. Add a test.
- New engine-specific quoting: update every lexer listed above, then add tests in each module.
- New Query tab action: declare it in `ui/shortcuts.rs` `actions!`, bind it under `QUERY_VIEW`, add `.on_action` in `QueryView::render`, and add a menu item in `header_controls` if visible.
- Change the row cap: `UiPrefs::query_row_limit`; the hard clamp of 500k lives in `run_*_with_limit`.
- New Vim command: add a match arm in `apply_normal_key` / `apply_visual_key`, return a `VimOutcome` with `consumed: true`, and add a test in `vim.rs`.
