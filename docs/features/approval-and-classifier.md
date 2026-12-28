# Approval and classifier

Every agent statement is classified before it reaches a driver. The connection's `AccessMode` then decides whether the statement runs now, is blocked, or waits for a human. Writes on `ApprovalRequired` connections become `ApprovalRecord`s in an in-memory `ApprovalManager`. The app renders each record as a card (drawer, docked sheet, toast). The user approves, edits and approves, or rejects. The bridge, never the UI, executes the approved statement, after re-checking policy.

## Key files

- `crates/manta-core/src/classifier/mod.rs` — `StatementKind`, `Classification`, `QueryClassifier::classify`, the sqlparser AST visitor, `function_effect`, the ClickHouse `INTO OUTFILE` scan and DuckDB `SUMMARIZE`.
- `crates/manta-core/src/classifier/mongo.rs` — `classify_mongo` for shell-style MQL.
- `crates/manta-core/src/classifier/redis.rs` — `parse_cli_args`, `parse_cli_tokens`, `classify_redis`, `is_read_only_redis_tokens`, command tables.
- `crates/manta-core/src/policy.rs` — `ExecutionIntent`, `PolicyDecision`, `check_execution`.
- `crates/manta-core/src/connection.rs` — `AccessMode`, `EnvTag`, `WorktreeKey`, `ConnectionConfig::requires_prod_auto_approve_warning`.
- `crates/manta-core/src/approval.rs` — `ApprovalRequest`, `ApprovalPreview`, `ApprovalDecision`, `ApprovalState`, `ApprovalRecord`, `ApprovalEvent`, `ApprovalManager`.
- `crates/manta-bridge/src/router.rs` — `mutate`, `execute_when_approved`, `audit`.
- `crates/manta-app/src/views/approval_drawer.rs` — `ApprovalCard` (gpui), `collapsed_docked_bar`, `finished_docked_bar`, `docked_placeholder_row`, `offscreen_toast`, `content`, `history_list`.
- `crates/manta-app/src/state.rs` — pure card helpers: `classify_approval_risk`, `ApprovalRisk`, `card_status`, `card_actions_enabled`, `waiting_count`, `approval_strip_text`, `outcome_text`.
- `crates/manta-app/src/panes/mod.rs` — `Shell` subscribes to approval events (`resync_approvals`) and places cards (`sync_approval_sheets`).

## Core types & functions

- `StatementKind` — `Read < Write < Ddl < Unknown < SessionSwitch` (order of `rank()`). Only `Read` is read-only.
- `Classification { kind, statement_count, reason }` — `reason` is shown to agents in error messages.
- `QueryClassifier::classify(engine, input)` — dispatches to Mongo or Redis, else parses with the engine's sqlparser dialect.
- `classify_mongo(input)` / `classify_redis(input)` — engine-specific classifiers.
- `check_execution(engine, access, intent, input) -> Result<PolicyDecision>` — returns `Allow`, `NeedsApproval` or `AutoApprove`, or an error (`SessionSwitchBlocked`, `QueryRejected`, `ReadOnlyBlocked`).
- `AccessMode::{ReadOnly, ApprovalRequired (default), AutoApprove}` — per connection, stored in `ConnectionConfig.access_mode`.
- `ApprovalManager::new(ttl)` — the app uses `APPROVAL_TTL` = 30 min; `Default` is also 30 min.
- `ApprovalManager::submit(request) -> id`, `get`, `subscribe() -> broadcast::Receiver<ApprovalEvent>`.
- `ApprovalManager::wait_for_decision(id)` — executor use; waits for the state to leave `Pending`; not counted as a waiter.
- `ApprovalManager::wait_until_terminal(id, timeout)` — CLI use. Counts as an active waiter (`WaiterGuard` decrements on drop). The first waiter sets `waiting_since_ms` and `request.wait_secs`. On timeout it returns the current non-terminal record.
- `ApprovalManager::decide(id, decision)` — valid only from `Pending`; otherwise returns `ApprovalNotPending`.
- `ApprovalManager::complete(id, Result<QueryResult, String>)` — valid only from `Executing`.
- `ApprovalManager::close_session(agent_session_id)` — cancels the session's pending records, then forgets all its records (any state).
- `ApprovalManager::reject_pending_for_connection`, `reject_pending_for_connection_session`, `pending_for_worktree`, `all_pending`, `records_for_session`.

## How it works

### Classification

1. **SQL engines** (`ClassifierKind::Sql`, every engine except MongoDB and the key-value engines):
   - `Parser::parse_sql` runs with the dialect in the engine's `SqlSyntaxSpec::parser_dialect` (`SqlParserDialectKind`). A parse error gives `Unknown`, with two exceptions:
     - ClickHouse `INTO OUTFILE` gives `Write`.
     - DuckDB `SUMMARIZE <table>` gives `Read`.
   - An empty batch gives `Unknown`.
2. `AstClassifierVisitor` starts at `Read` and only promotes (`promote` keeps the highest rank):
   - Each statement goes through `classify_single_statement`:
     - `Query`, `Explain`, `Show*` -> `Read`.
     - `Use`, `Set`, `Reset`, `Discard`, `Attach*`, `Listen`, cursor and prepare statements -> `SessionSwitch`.
     - `Insert`, `Update`, `Delete`, `Merge`, `Copy`, `Call`/`Execute`, transaction control -> `Write`.
     - `Create*`, `Alter*`, `Drop`, `Truncate`, grants -> `Ddl`.
   - `SELECT ... INTO` -> `Write`.
   - Postgres `SET LOCAL` and `SET TRANSACTION` (`is_transaction_scoped_set`) -> `Write` instead of `SessionSwitch`.
   - Function calls in expressions or table factors are checked by `function_effect` per engine (e.g. PG `set_config`, `pg_advisory_*` -> `SessionSwitch`; MySQL `load_file`, SQLite `load_extension`/`writefile` -> `Write`). A trailing `*` in a table entry is a prefix glob (`pattern_matches`). `SqlSyntaxSpec::extra_dangerous_functions` adds engine-specific entries on top.
   - A mixed batch takes the highest-ranked kind.
3. **Mongo** (`classify_mongo`):
   - `use <db>` -> `SessionSwitch`.
   - Input must be `db.<coll>.<op>(...)`, `db.getCollection(...).<op>(...)` `db.runCommand({...})`, `db.adminCommand({...})` or `db.createCollection(...)`. Arguments may use relaxed JSON (`classifier/mql_relax.rs`). Only the cursor chains in `ALLOWED_CURSOR_CHAINS` (`sort`, `skip`, `limit`, `projection`, `maxTimeMS`, `explain`) may follow. Any other trailing content -> `Unknown`, which blocks `; db.x.drop()` smuggling.
   - `find`, `count*`, `distinct` (with JSON-object filters), `getIndexes`, `listIndexes`, `stats` and `validate` without `repair` -> `Read`.
   - `insert*`, `update*`, `replaceOne`, `delete*`, `findOneAnd*`, `bulkWrite` -> `Write`.
   - Index and collection create/drop/rename -> `Ddl`.
   - `aggregate` with `$out` or `$merge` -> `Write`.
   - `runCommand` is checked against `READ_ONLY_RUN_COMMANDS`, `adminCommand` against `READ_ONLY_ADMIN_COMMANDS`. The first key in document order is the command; duplicate top-level keys -> `Unknown`.
4. **Redis, Valkey, KeyDB and Dragonfly** (`classify_redis`):
   - `parse_cli_args` handles quotes and escapes (`\a`, `\b` and `\xHH` only in double quotes), returns the exact bytes, and rejects unquoted `\r`/`\n` (no multi-command batches). The driver sends these bytes. `parse_cli_tokens` is the same as text, for classification and display only.
   - The first token is looked up in `READ_ONLY_COMMANDS`, `SESSION_SWITCH_COMMANDS` (`SELECT`, `AUTH`, `HELLO`, `SUBSCRIBE`, `MONITOR`, `QUIT`, `RESET`, ...), `WRITE_COMMANDS` and `DDL_ADMIN_COMMANDS`.
   - Subcommand-aware handling applies to `CONFIG`, `MEMORY`, `OBJECT`, `CLIENT`, `LATENCY`, `SLOWLOG`, `COMMAND`, `ACL`, `PUBSUB`, `FUNCTION` and `SCRIPT`.
   - Anything else -> `Unknown`. This holds for commands that only Valkey, KeyDB or Dragonfly have, such as `COMMANDLOG`, `KEYDB.NHGET` and `STICK`. Do not take over the flags of `COMMAND`: KeyDB calls `KEYDB.NHSET` read-only, but it writes.
   - Commands that change the session or block (`MULTI`, `WATCH`, `BLPOP`, `XREAD BLOCK`, ...) are `SessionSwitch`. `session_block_reason` refuses exactly the `SessionSwitch` commands, so agents, scripts, `execute_write` and the Query editor share one list. The message points to the DB CLI tab, whose commands are not classified; that tab is refused on Read-Only connections.
   - The skill text (`skill.rs`) names the reads that agents may run. A test checks that each one is classified as `Read`.

### Policy (`check_execution`)

- `SessionSwitch` is always an error: each run uses an arbitrary pooled connection. The advice in the message depends on the engine's `ClassifierKind`.
- `Read` intent (`manta query`, previews, schema-free reads):
  - A read-only statement gives `Allow`.
  - Anything else gives `QueryRejected` ("use `manta mutate`").
- `Mutate` intent:
  - A read-only statement gives `QueryRejected` ("use `manta query`").
  - Otherwise the connection's access mode decides: `ReadOnly` -> `ReadOnlyBlocked`, `AutoApprove` -> `AutoApprove`, `ApprovalRequired` -> `NeedsApproval`.
- `Unknown` is not read-only, so unparseable input can never be `manta query`'d. With `Mutate` intent it follows the access mode.

### Approval flow (bridge side, `router::mutate`)

1. Check policy on the request scope, fetch the driver, then `reverify_live_scope`.
2. If `--preview` is given:
   - Check the preview with `AccessMode::ReadOnly` and `Read` intent.
   - Run it under the agent timeout with limit 50.
   - Wrap the result in `ApprovalPreview`.
3. Reverify the scope again and take the policy decision on the live scope.
4. `AutoApprove`: run `execute_write` in a detached task, call `audit`, and return `MutateOutcome { approval_id: None, state }`.
5. `NeedsApproval`:
   1. Build `ApprovalRequest::new(worktree, agent_session_id, engine, agent_name, statement, kind, reason)` (with the preview, if any) and call `submit`.
   2. Re-check auth. If it was revoked meanwhile: a workspace request gets a `Reject` decision (or `complete(Err)` if a human already approved); a worktree request gets `close_session`.
   3. Spawn `execute_when_approved` and call `wait_until_terminal(clamp_wait(wait_secs))`.
6. `execute_when_approved`:
   1. Wait for `Executing { statement, edited }`.
   2. Fetch the driver and re-resolve the access mode: live workspace config, or the live token scope falling back to the submit-time scope.
   3. Re-run `check_execution(Mutate)`. This also validates a human-edited statement.
   4. Call `execute_write`, then `complete`, then `audit`.
7. The agent gets exit code 3 or a `pending` status while the record is not terminal. It then calls `wait <id>` / `wait_approval`.

### State machine

`Pending -> Executing{statement, edited} -> Executed{result} | Failed{error}`. Other transitions:
- `Pending -> Rejected{note}` (user decision).
- `Pending -> Expired` (TTL timer spawned in `submit`).
- `Pending -> Cancelled` (`close_session`).

Every change publishes to the record's `watch` channel and to the `broadcast` channel (capacity 128) as `ApprovalEvent::Changed(record)`.

### Drawer UI

- `Shell` seeds from `approvals.all_pending()` and listens on `approvals.subscribe()`. On each event it re-syncs (`resync_approvals`) and creates or updates `ApprovalCard` entities (`set_record`).
- Card placement (`CardPresentation`, set by `Shell::sync_approval_sheets`):
  - Docked full-bleed under the requesting agent's pane when that pane is visible.
  - Cards stay in their target worktree. The docked sheet and the tab badge find a session's cards across all worktrees (`session_pending_count`, `latest_finished_for_session`), so a cross-connection approval docks under the asking tab. Its header then shows `→ <connection>/<database>` and a `not this tab's database` pill (`CardPresentation::Docked { foreign }`).
  - Otherwise in `RightDock::Approvals`.
  - Off-tab and external-MCP pending approvals also raise `offscreen_toast`.
- A card shows:
  - the agent name, reason, highlighted SQL and preview rows.
  - risk from `classify_approval_risk`: `destructive` = DDL or verb in `DELETE/DROP/TRUNCATE/DEL/UNLINK/FLUSHDB/FLUSHALL`; `is_prod` = `EnvTag::Prod`; `high_risk` = either.
  - status text from `card_status`, e.g. "Agent waiting · Ns" countdown from `wait_secs`, or "Agent paused · <expiry>".
- Actions:
  - Approve & Run sends `ApprovalDecision::Approve`.
  - Edit & Run (`run_edited`) first runs `check_execution(engine, meta.access, Mutate, edited)` locally and refuses blocked statements, then sends `EditAndApprove`.
  - Reject sends `Reject { note }`, with an optional note.
- Actions are enabled only when `card_actions_enabled(busy, state)`, i.e. not busy and `Pending`. `decide` runs on the tokio runtime. `ApprovalNotPending`/`ApprovalNotFound` show an info message ("already decided or its agent session closed").
- `UiEvent::AuditLogged` feeds the history (`history_list`).

## Persistence & config

- Approvals are in memory only and lost on app exit.
- Per-connection `access_mode`, `env_tag` and `agent_query_timeout_secs` (default 30, 0 = no limit) live in `ConnectionConfig`, persisted by `manta-drivers::store::ConnectionStore`.
- An edit is pushed to live sessions by `BridgeHandle::update_connection`.
- The pending wait defaults are server-side (`BridgeConfig`: 90 s default, 600 s max), plus `MANTA_WAIT_SECS` on the CLI. MCP clamps waits to 1..=60, default 30.

## Invariants & gotchas

- The classifier must stay conservative: any doubt gives `Unknown` (never `Read`). Adding a statement to the `Read` arm lets agents run it with no approval.
- `promote` never demotes. Order matters only through `rank()`. Changing ranks changes the outcome of mixed batches.
- The UI only records decisions. Never call `execute_write` from the app for an approval; the bridge task does it, so connection edits and revocation are honored.
- `decide` and `complete` hold the manager mutex, so concurrent approvals resolve to exactly one winner (see `concurrent_approve_only_one_wins`).
- `close_session` forgets `Executing` records too. A later `complete` then gets `ApprovalNotFound`, and the bridge still audits with the suffix `(session closed)`.
- `Wait` on another session's id returns the same `approval not found` body as an unknown id. This is intentional (no existence oracle).
- `wait_secs` on the record is set only by the first waiter. The UI countdown depends on it.
- `ConnectionConfig::requires_prod_auto_approve_warning` flags `Prod` + `AutoApprove`. Keep the warning when touching connection forms.
- The skill text tells agents not to re-send `mutate` after exit 3. Duplicate submits create duplicate cards.

## Tests

- `crates/manta-core/tests/approval_v2.rs` — state machine, waiters, expiry, concurrency, `close_session`, `reject_pending_for_connection*`.
- `crates/manta-core/tests/classifier_and_approval.rs`, `classifier_functions_and_policy.rs`, `core_contracts.rs` — classifier cases and `check_execution`.
- Inline unit tests in `classifier/mod.rs`, `mongo.rs`, `redis.rs`.
- `crates/manta-bridge/tests/bridge_integration.rs` — end-to-end approval over IPC, including revocation races.
- Run: `cargo test -p manta-core`, `cargo test -p manta-bridge`. App helpers: `cargo test -p manta-app --lib state`.

## Common changes

- **Treat a new SQL statement as read-only:** add its `Statement::` variant to the `Read` arm of `classify_single_statement`. Add positive and negative cases in `classifier_and_approval.rs`.
- **Flag a dangerous function:** add it to the engine's list in `function_effect` (`*_WRITE` or `*_SESSION`; a trailing `*` is a prefix). Add a test in `classifier_functions_and_policy.rs`.
- **New Redis command:** add it to the right table in `redis.rs`, or add a subcommand match arm in `classify_tokens`.
- **New access mode:** extend `AccessMode`, the `match access` in `check_execution`, connection form UI, `render_skill` text, and `access_mode` handling in `execute_when_approved`.
- **New card action:** add an `ApprovalDecision` variant, handle it in `ApprovalManager::decide`, `execute_when_approved` and `ApprovalCard::actions`, and test it in `approval_v2.rs`.
