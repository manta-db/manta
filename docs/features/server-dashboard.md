# Server Dashboard

The Server Dashboard is a per-worktree workspace tab (`TabKind::ServerDashboard`) with three sub-tabs. **Sessions** shows live sessions and summary metrics, with Cancel/Terminate actions (PostgreSQL, MySQL, MariaDB, ClickHouse, Redshift, Doris, StarRocks, Trino, Presto, Druid, Snowflake, BigQuery, Databricks, MongoDB and the key-value engines). **Maintenance** runs engine-specific commands such as VACUUM, ANALYZE, REINDEX, OPTIMIZE/CHECK TABLE, PRAGMA integrity_check and CHECKPOINT, plus validate, collStats and compact on MongoDB and the slow log, memory doctor, `BGSAVE` and `BGREWRITEAOF` on Redis (PostgreSQL, MySQL, MariaDB, SQLite, DuckDB, ClickHouse, Redshift, Doris, StarRocks, MongoDB and the key-value engines). **Users & Roles** lists roles and their grants and builds GRANT/REVOKE statements (PostgreSQL, MySQL, MariaDB, ClickHouse, Redshift, Doris, StarRocks, MongoDB and the key-value engines). Per-engine behavior lives in a `DashboardDialect` resolved by `server_dashboard::dashboard_dialect`; the `EngineFeatures` flags `supports_sessions`, `supports_maintenance` and `supports_users_roles` must match it. The code has two layers. The domain layer has no GPUI and builds SQL strings, parses results and runs safety checks. The GPUI view runs those strings through the connection's driver on the tokio runtime.

## Key files
- `crates/manta-app/src/server_dashboard/mod.rs`: GPUI-free domain logic: shared types, filters, access checks and formatters.
- `crates/manta-app/src/server_dashboard/dialect.rs`: the `DashboardDialect` trait and the `dashboard_dialect` resolver. One file per engine family next to it holds that family's SQL builders and result parsers.
- `crates/manta-app/src/views/server_dashboard.rs`: `ServerDashboardView`. It holds view state, async loading, auto-refresh, confirmation flows, rendering, the RightDock inspector element and the header controls. Its unit tests are in `mod header_tests`.
- `crates/manta-app/src/panes/mod.rs`: `Shell` wiring. Relevant items: the `server_dashboards` map, `ensure_server_dashboard_views`, `open_server_dashboard`, `open_server_dashboard_in_active`, event subscription, `close_tab` cleanup, connection removal cleanup, the `set_connection_meta` push on connection list changes, and the `ActiveInspectorKind::ServerDashboard` / `WeakInspectorHost::ServerDashboard` inspector plumbing.
- `crates/manta-app/src/state.rs`: `TabKind::ServerDashboard` (title "Server Dashboard") and `Worktree::open_server_dashboard`, which keeps one tab per worktree. Its test is `open_server_dashboard_is_singleton_per_worktree`.
- `crates/manta-app/src/panes/explorer_pane.rs`: the "Server Dashboard" item in the explorer context menu.
- `crates/manta-app/src/plus_menu.rs`, `views/plus_menu.rs`: `PlusAction::OpenServerDashboard`.
- `crates/manta-app/src/ui/palette_search.rs`, `views/command_palette.rs`: `AppAction::OpenServerDashboard`.
- `crates/manta-app/src/panes/workspace_pane.rs`: the tab icon (`IconName::Server`) and the body/header dispatch for `TabKind::ServerDashboard`.
- `crates/manta-app/tests/server_dashboard.rs`: integration tests against real drivers.

## Core types & functions
`server_dashboard.rs` (domain):
- `DashboardSubTab { Sessions, Maintenance, UsersRoles }`: the sub-tab selector.
- `supports_sessions(engine)` / `supports_users_roles(engine)`: read the engine's dashboard support; see the engine lists above.
- `default_sub_tab(engine)`: returns Sessions if the engine supports sessions, otherwise Maintenance.
- `ServerSession`: one session row with `id`, `user`, `database`, `state`, `command`, `duration_secs`, `wait_event`, `client_addr`, `query`, `is_self` and `is_active`.
- `ServerMetrics`: `active_connections`, `total_connections`, `max_connections`, `uptime_secs`, `server_version`, `extra: Vec<(String, String)>` for engine-specific cards, and `problems: Vec<String>`, shown in red above the metrics.
- `SessionAction { CancelQuery, TerminateSession }`, with `label()` and `verb()`.
- `build_session_action_sql(engine, action, id)`: PG builds `pg_cancel_backend` / `pg_terminate_backend`. MySQL/MariaDB build `KILL QUERY n` / `KILL n`. Returns `None` if `id <= 0` or the engine is not supported.
- `check_session_action(access, is_self)`: returns Err for `AccessMode::ReadOnly` or for Manta's own session.
- `sessions_query(engine)`: PG reads `pg_stat_activity`. MySQL/MariaDB read `information_schema.PROCESSLIST`. Both queries use `LIMIT 200`, and column order is fixed.
- `metrics_query(engine)`: PG returns max_connections, uptime, db size, cache hit % and version. MySQL/MariaDB return `@@global.max_connections` and `@@version`.
- `optional_status_query(engine)`: best-effort query for Uptime, Slow_queries and Questions. MySQL reads `performance_schema.global_status`. MariaDB reads `information_schema.GLOBAL_STATUS`.
- `parse_sessions(engine, &QueryResult)`: positional parser. Rows with a non-integer id are dropped.
- `parse_metrics(engine, sessions, primary, status)`: derives connection counts from `sessions` and fills the remaining fields from the query results.
- `filter_sessions(sessions, active_only, search)`: case-insensitive substring match over id, user, db, state, command, query and client_addr.
- `MaintenanceOp`: `Vacuum`, `VacuumAnalyze`, `Analyze`, `Reindex`, `OptimizeTable`, `CheckTable`, `IntegrityCheck`, `Checkpoint`, `MongoValidate`, `MongoCollStats`, `MongoCompact`, `RedisSlowLog`, `RedisMemoryDoctor`, `RedisSlowLogReset`, `RedisBgSave`, `RedisRewriteAof`. Methods: `label`, `description`, `is_read_only` (true for IntegrityCheck, MongoValidate, MongoCollStats, RedisSlowLog and RedisMemoryDoctor), `runs_in_background` (true for RedisBgSave and RedisRewriteAof) and `scope_kind(engine)`.
- `OpScopeKind { DatabaseOnly, TableOnly, DatabaseOrTable }` and `MaintenanceScope { Database, Table(String) }`.
- `available_ops(engine)`: ordered op list per engine. The first entry is the default selection.
- `build_maintenance_sql(engine, op, scope, database) -> Result<String, String>`: quotes table names with `split_object_ref` and `quote_qualified`. Returns Err for an unsupported op, for MySQL table-only ops with no table, and for PG `REINDEX DATABASE` with an empty db name.
- `check_maintenance_access(access, op)`: ReadOnly allows only read-only ops.
- `ServerRole` (`name`, `host`, `can_login`, `is_superuser`, `can_create_db`, `can_create_role`, `connection_limit`): `key()` returns `name@host` and is used as the selection id. `display_label()` returns `'name'@'host'`.
- `roles_query` (PG `pg_roles`, MySQL `mysql.user`, `LIMIT 500`) and `parse_roles`: parsing looks up columns by name, not by position.
- `role_grants_query(engine, role)` and `parse_role_grants`: PG uses information_schema table and column grants. MySQL uses `SHOW GRANTS FOR 'u'@'h'`.
- `GrantAction { Grant, Revoke }`, `GrantScopeKind { Database, Table, Columns }` (`ALL`), and `Privilege` (`sql_keyword`, `label`).
- `available_privileges(engine, scope)` and `prune_privileges_for_scope(...)`: if pruning leaves nothing, the first valid privilege is kept.
- `check_grant_access(access)`: returns Err for ReadOnly.
- `connected_user_query(engine)` and `parse_connected_user`: ask the server which user Manta is connected as, for `grant_warning`. `role_check_query(engine, role)` and `role_exists`: find out right before a change if the user still exists. `grants_change_roles(engine)`: whether a change can alter the list of users. Only Redis uses these.
- `build_grant_sql(engine, action, role, scope, database, table, columns_csv, privileges)`: builds the fully quoted GRANT or REVOKE statement.
- Formatters: `format_duration(Option<f64>)` (returns "—" for None), `format_uptime(u64)`, `format_bytes(u64)` (binary units) and `preview_sql(sql, max_chars)` (collapses whitespace and appends "…").

`views/server_dashboard.rs` (view):
- `ServerDashboardView::new(key, &ConnectionConfig, initial_tables, &Services, window, cx)`.
- `ServerDashboardEvent { OpenInQuery(String), ToggleInspector, InspectorChanged }`: emitted to `Shell`.
- Public methods: `refresh_sessions`, `set_connection_meta`, `set_tables`, `is_inspector_open`, `set_inspector_open`, `inspector_element` and `header_controls`.
- Private actions: `load_tables`, `set_auto_refresh`, `request_session_action`, `execute_pending_session_action`, `select_maintenance_op`, `current_maintenance_scope`, `current_maintenance_sql`, `run_maintenance`, `refresh_roles`, `select_role`, `refresh_role_grants`, `current_grant_sql`, `run_grant_sql` and `set_sub_tab`.
- Constants: `AUTO_REFRESH_INTERVAL` (5 s), `MAX_PREVIEW_CHARS` (90) and `MAX_OUTPUT_ROWS` (100).
- `sd_header_partition(pane_px, present, tab_count)`: decides which header controls stay inline and which fold into the `⋯` menu (`SdControl` enum).

## How it works
1. **Opening.** Entry points are the explorer menu, `PlusAction::OpenServerDashboard` and `AppAction::OpenServerDashboard`. All of them call `Shell::open_server_dashboard(key)`, which runs these steps:
   1. Selects the worktree.
   2. Starts `load_objects` if the schema is not loaded.
   3. Calls `Worktree::open_server_dashboard()`. This focuses the existing tab or opens a new one.
   4. Calls `ensure_server_dashboard_views`.
   5. Focuses the view.
2. **View creation.** `ensure_server_dashboard_views` creates a view for each `ServerDashboard` tab in the active worktree that has no entry in `server_dashboards`. It passes the table names (`schema.name`) from `self.schemas`, keeping only objects whose kind is `table` or `base table`. It also subscribes to the view's events:
   - `OpenInQuery(sql)` calls `open_query_with`.
   - `ToggleInspector` opens or closes `RightDock`.
   - `InspectorChanged` calls `sync_inspector_flags`.

   This function also runs on worktree activation, so tabs restored from the workspace file get their views lazily.
3. **Init.** `new` picks `default_sub_tab` and selects the first op from `available_ops`. If the engine supports sessions, it calls `refresh_sessions`. If `initial_tables` is empty, it calls `load_tables`, which runs `driver.get_schema` itself.
4. **Session and metrics load** (`refresh_sessions`). The work runs on `runtime.spawn` (tokio) and is awaited in `cx.spawn`:
   1. `manager.driver(conn)`.
   2. `execute_read(db, sessions_query, Some(200))`, then `parse_sessions`.
   3. `execute_read(metrics_query, metrics_row_limit(engine)).ok()` (one row, or all rows on Redis) and `execute_read(optional_status_query, Some(16)).ok()`. Failures of these two queries are swallowed.
   4. `parse_metrics`.

   The result goes into `sessions: Loadable<(Vec<ServerSession>, ServerMetrics)>`, and the view emits `InspectorChanged`. The task is stored in `load_task`. Replacing a `Task` drops the old one, which cancels a superseded load.
5. **Polling.** `set_auto_refresh(true)` refreshes once, then stores a loop task in `refresh_timer`. Every 5 s the loop calls `refresh_sessions`, but only if `sub_tab == Sessions` and no session action is in flight (`!action_busy`). The loop exits when `auto_refresh` is false or the view is dropped. If a load fails while auto-refresh is on, auto-refresh turns itself off.
6. **Kill and cancel.** Each row's Cancel/Terminate button calls `request_session_action(id, is_self, action)`:
   1. `check_session_action` runs. On failure the view sets `action_status` to the error.
   2. Otherwise `build_session_action_sql` builds the SQL, and the view stores it in `pending_action` and shows an inline confirmation with the exact SQL.
   3. On confirm, `execute_pending_session_action` re-checks access and calls `driver.execute_write(db, sql)`. An ID means nothing on another server, so `SessionSource::check` first refuses if the list came from another driver. For a key-value engine it also sends `PING` and refuses if another process answers than the one that gave the list.
   4. On success the view sets `action_status` and calls `refresh_sessions`.

   The row buttons are disabled when the connection is read-only, the row `is_self`, or `action_busy` is set.
7. **Inspector.** `inspector_element` renders the selected session's full SQL in RightDock, with "Copy SQL" and "Open in Query" buttons. Open in Query emits `OpenInQuery`. It only renders on the Sessions sub-tab.
8. **Maintenance.** The user picks an op and a scope table. The SQL preview comes from `current_maintenance_sql`. A confirm step sets `confirm_maintenance`, then `run_maintenance` runs:
   1. Calls `check_maintenance_access`, then builds the SQL.
   2. Read-only ops call `execute_read(.., Some(100))`. `format_maintenance_output` turns the rows into lines: the cell values joined with `" | "`, unless the dialect has its own form.
   3. All other ops call `execute_write`.

   The result is stored in `maint_output` as `MaintenanceResult { sql, title, rows }` or as an error string. The SQL can also go to "Open in Query".
9. **Users & Roles.** Roles load lazily the first time the sub-tab is opened (`roles_loaded_once`), or when Refresh is clicked. After a load, the view keeps the selection if its `key()` still exists, and otherwise selects the first role. Selecting a role loads its grants. The builder works as follows:
   - `current_grant_sql` falls back to `tables.first()` when no table is chosen.
   - A confirm step sets `confirm_grant`.
   - `run_grant_sql` calls `check_grant_access`, then `execute_write`, then reloads the role's grants. If `grants_change_roles`, it reloads the whole list instead (`load_roles`), keeps the selection, and shows the old list until the new one is there.
10. **Live connection changes.** When the connection list updates, `Shell` calls `set_connection_meta(name, access)` on every dashboard. Switching to ReadOnly clears `pending_action`, `confirm_maintenance` and `confirm_grant`. If the connection may lead to another server or user, `connection_changed` drops the sessions, the pending action and `connected_user`. After the new connection, `reconnected` loads the sessions again.
11. **Teardown.** `close_tab` removes the entry from `server_dashboards`, and removing a connection drops all of its dashboards. Dropping the view drops its tasks, which cancels them.

## Redis, Valkey, KeyDB and Dragonfly
`server_dashboard/redis.rs`, one `RedisDashboard` for each engine with its name. The operations follow the server and not the engine: `ops_of_server` leaves out the memory doctor and the AOF rewrite if `KvCapabilities` says that the server lacks them, so a Redis connection to a Dragonfly server does not offer them either. `MEMORY HELP` tells about the doctor, because Redis 6.2 and KeyDB do not know `COMMAND INFO MEMORY|DOCTOR`; `COMMAND INFO` tells about `BGREWRITEAOF`. If the server refuses the question, both stay, and the server answers when they are run. Dragonfly sends no times for "Last save", and its `CLIENT LIST` names no user and no command. The view asks for `DataModel::KeyValue` where a label or control does not fit Redis (`Age`, `Client`, `COMMAND PREVIEW`, no Cancel button, no scope switch).
- **Sessions** are the lines of `CLIENT LIST`, which arrives as one text cell. Every client is parsed, counted and searched. The table lists the first `MAX_LISTED_SESSIONS` (200) matches and `sessions_note` says so. `is_active` means that the client sent a command in the last second. `query` holds the other fields of the line, not a statement.
- **`is_self`** is every client named `manta`. The driver sends `CLIENT SETNAME manta` on each new connection, so the connections of other Manta windows and of colleagues count as well and cannot be killed from here.
- **Kill** runs `CLIENT KILL ID n`. The server answers `0` if nobody was disconnected, which `session_action_problem` turns into an error message.
- **Metrics** come from `INFO`, a table of about 200 rows, so `metrics_row_limit` is `None`. A value that the server does not send is left out. A failed save or a lost link to the primary goes into `problems`. A server with a failed save answers `PING` with `MISCONF`; `RedisDriver::connect` accepts that, so that the dashboard can show the problem.
- **Maintenance.** The slow log is one line per command (time, duration, client, command), newest first. Arguments are written as in `redis-cli`, so quotes in the data show as `\"`. A text that looks exactly like the driver's escaped form of binary data cannot be told from it. An entry that cannot be read is shown as it came. The arguments are user data: they stay in the view and never go to a log or the history. `BGSAVE` and `BGREWRITEAOF` only start the work (`runs_in_background`), so the title of the result is the server's own answer, such as "Background saving started".
- **Cluster.** Every reply has the rows of all primaries, with `node` as the last column. `by_node` takes it off, so the parsers see what one server sends. `ServerSession::node` is set only here, and `key()` is the ID together with the node, because two nodes can use the same ID. `CLIENT KILL` is not offered (`action_refusal`, shown as the tooltip), and the driver refuses it too. `cut_sessions` gives each node the same share of the 200 rows. Metrics are the sum of all nodes, but the uptime is that of the node that started last, and the last save is the oldest one. Problems and the lines of the slow log name their node. A user is listed once, with the rights that every node gives, and with "Missing on 1 node" if a node does not have it (`ServerRole::missing_on`). If the nodes do not agree about a user, the rights are shown for each node, and a user that is missing on one of them cannot be changed: `missing_role_text` names that node. Changes go to every primary, but not to replicas. While a primary is down, the dashboard fails as a whole and names it, and changes are refused. This is accepted for now. If a change ran on some nodes only, the users are read again.
- **Users** come from `ACL LIST`, rights from `ACL GETUSER`. The driver removes password hashes, and the view shows only their number. A user name that is not text is kept in its `KvBytes::display` form. Grant and revoke are `ACL SETUSER name +@category` and `-@category`, for the whole server. `ACL SETUSER` creates a user that does not exist, so `ACL GETUSER` runs right before it. If the user is gone, nothing is changed and the list is loaded again. A user deleted between these two commands still comes back, switched off. `grant_warning` warns about a revoke from the user that `ACL WHOAMI` names, which is not always the user name of the connection: without a password Manta is connected as `default`. If the server does not answer `ACL WHOAMI`, the warning appears for every user. `users_error` says "This server does not support ACL users." only for an unknown command.

## Persistence & config
- Only the tab itself persists, as `TabKind::ServerDashboard` in the workspace state. The fixture `tests/fixtures/workspace_v1.json` contains `"data": "ServerDashboard"`.
- View state is in memory only and resets when the view is recreated. That state includes the sub-tab, filters, auto-refresh, selection and outputs.
- No config keys. The refresh interval and row limits are constants.
- Env vars are used by tests only: `MANTA_TEST_PG_URL`, `MANTA_TEST_MYSQL_URL`, and `MANTA_TEST_MYSQL_ENGINE` (`mariadb` selects MariaDb, anything else selects MySql).

## Invariants & gotchas
- `parse_sessions` and `parse_metrics` read columns **by position**. A change to the column list or order in `sessions_query` or `metrics_query` must be made in the parser too. PG session columns 0..9 are id, username, database_name, state, command, duration_secs, wait_event, client_addr, query, is_self. The MySQL session list has no wait_event, so its client_addr is at 6, query at 7 and is_self at 8. `parse_roles`, by contrast, reads columns by name.
- `is_active` is defined differently per engine. PG: `state == "active"`. MySQL/MariaDB: `command` is not `Sleep` or `Daemon`. `active_connections` and `total_connections` are counted from the parsed sessions, so they are capped at 200 rows. Redis is the exception: `CLIENT LIST` arrives whole, so all clients count as sessions, and `total_connections` comes from `INFO` when the server sends it. On PG they also include non-client backends such as background workers, because `command` is `backend_type`.
- Safety checks are enforced in both layers. The domain functions `check_*_access` reject actions under `AccessMode::ReadOnly`. The view re-checks before executing, and UI buttons are also disabled. A new action needs both layers. `ApprovalRequired` and `AutoApprove` are not blocked: once the inline confirmation passes, the view calls `driver.execute_write` directly.
- Never allow actions on `is_self`, Manta's own inspection connection. `execute_pending_session_action` re-checks with `is_self = false` and relies on the earlier check in `request_session_action` and on the disabled button.
- Session IDs are interpolated as integers. `build_session_action_sql` rejects `id <= 0`. Keep IDs as `i64` and never splice strings into this SQL.
- Identifiers must go through `quote_ident` or `quote_qualified` (from `manta_drivers::sql_util`). String literals such as MySQL user and host go through the private `quote_sql_string`, which doubles `'`. The tests assert the exact escaped output.
- Metrics and status queries are best-effort and use `.ok()`. Only a failure of the sessions query fails the load. Do not make metrics failures fatal: `performance_schema` is often disabled.
- For a `DatabaseOrTable` op with no table selected, `current_maintenance_scope` falls back to `Database`, which is a whole-database run. MySQL ops are `TableOnly` and return an error without a table.
- Read-only maintenance ops must use `execute_read`. `MaintenanceOp::is_read_only` lists them. A new read-only op needs `is_read_only` updated, or it becomes blocked on ReadOnly connections and runs through `execute_write`.
- Auto-refresh skips ticks while `action_busy` is set or a different sub-tab is active. It turns itself off after an error and never restarts on its own.
- Changing the GRANT scope must call `prune_privileges_for_scope`, so that invisible stale privileges are never emitted.
- The dashboard is a singleton per worktree (`Worktree::open_server_dashboard`). Views are keyed by `(WorktreeKey, TabId)`.
- `sd_header_partition` widths are hard-coded. `header_tests` asserts the exact fold boundaries (840 vs 839 px), so a width change must update that test.

## Tests
- Unit tests for the domain layer are in `mod tests` in `crates/manta-app/src/server_dashboard.rs`. They cover SQL builders, parsers, filters, guards, formatters and grant building. Header layout tests are in `mod header_tests` in `views/server_dashboard.rs`. The singleton test is in `state.rs`.
- Integration tests are in `crates/manta-app/tests/server_dashboard.rs`. The SQLite and DuckDB maintenance tests always run. The live PG and MySQL/MariaDB tests are `#[ignore]` and need the env vars listed above. They also exercise a command tunnel through a `python3` forwarder script.
- Commands:
  - `cargo test -p manta-app --test server_dashboard`
  - Live tests: `MANTA_TEST_PG_URL=postgres://u:p@host:5432/db cargo test -p manta-app --test server_dashboard -- --ignored`
  - Unit tests: `cargo test -p manta-app server_dashboard`

## Common changes
- **Add a summary metric (PG).** Add a column to `metrics_query`, then read it by index in `parse_metrics` and push a `(label, value)` pair to `metrics.extra`. The view renders `extra` as cards. Update `parse_pg_sessions_metrics_and_filter`.
- **Add a MySQL status metric.** Add the variable name to both `IN (...)` lists in `optional_status_query`, then add a match arm in `parse_metrics`.
- **Add a session column.** Add it to `sessions_query` for every engine at a fixed position. Add the field to `ServerSession` and set it in both `parse_sessions` arms. Update `filter_sessions` if the column should be searchable, then render it in `render_sessions`.
- **Support a new engine for sessions.** Make these changes, then add unit tests with a fake `QueryResult`:
  - Extend `supports_sessions`, `sessions_query` and `metrics_query`.
  - Extend `optional_status_query` if needed.
  - Add arms to `parse_sessions`, `parse_metrics` and `build_session_action_sql`.
- **Add a maintenance op.** Make these changes, then extend `maintenance_sql_quoting_and_access_checks` and the integration test for the engine:
  - Add a `MaintenanceOp` variant, with `label` and `description`.
  - Add a `scope_kind` arm and list the op in `available_ops(engine)`. The first entry is the default.
  - Add a `build_maintenance_sql` arm.
  - Update `is_read_only` if the op is read-only.
- **Add a privilege.** Add it to `Privilege` (`sql_keyword` and `label`) and to the matching `available_privileges` arms. Check `prune_privileges_for_scope` behavior.
- **Change the refresh interval or limits.** Edit `AUTO_REFRESH_INTERVAL`, `MAX_OUTPUT_ROWS`, or the `LIMIT 200` / `Some(200)` pair in `sessions_query` and `refresh_sessions`. Keep the last two in sync.
