# Drivers

The driver layer turns a saved `ConnectionConfig` plus `ResolvedSecrets` into a live `Arc<dyn DriverAdapter>` for one of 9 engines (SQLite/SQLCipher, PostgreSQL, MySQL, MariaDB, MSSQL, ClickHouse, DuckDB, MongoDB, Redis). The trait and its result types are defined in `manta-core`. The implementations, the per-connection driver cache (`ConnectionManager`), cancel-by-drop helpers, and SQL builders are in `manta-drivers`. The UI and the agent bridge both get drivers through `DriverProvider::driver(connection_id)`.

## Key files
- `crates/manta-core/src/driver.rs`: `DriverAdapter` trait, `DriverRegistry`, `DriverProvider`, the `Value` cell type, and the schema, result, mutation and import message types.
- `crates/manta-core/src/connection.rs`: `EngineKind` (with `data_model`, `short_badge` and `implicit_default_database`), `ConnectionConfig` and `ResolvedSecrets`.
- `crates/manta-core/src/error.rs`: `MantaError` / `Result`. `Debug` is hand-written so it never prints the raw SSH host key.
- `crates/manta-drivers/src/lib.rs`: `register_builtin_drivers`, which registers one factory per enabled cargo feature.
- `crates/manta-drivers/src/manager.rs`: `ConnectionManager`, the cache of one driver per connection id. Also holds test-connect, retire and maintenance mode.
- `crates/manta-drivers/src/cancel.rs`: `Executions` / `ExecGuard`, server-side cancel when a future is dropped. Used by Postgres and MySQL only.
- `crates/manta-drivers/src/sql_util.rs`: identifier quoting, page, select, edit, insert, delete and batch-insert SQL builders, and bind-order helpers.
- `crates/manta-drivers/src/sqlite.rs`: rusqlite on `spawn_blocking` with one connection. Also covers remote SQLite over SSH (download, then upload after writes).
- `crates/manta-drivers/src/postgres.rs`: `deadpool_postgres`, with one pool per database created lazily (`POOL_SIZE` = 8).
- `crates/manta-drivers/src/mysql.rs`: `mysql_async` pool. Serves both `MySql` and `MariaDb`.
- `crates/manta-drivers/src/mssql.rs`: `tiberius` (TDS 7.3+) with a single `Mutex<Client>`.
- `crates/manta-drivers/src/clickhouse.rs`: hand-written HTTP/1.1 client using `JSONCompact` output.
- `crates/manta-drivers/src/duckdb.rs`: embedded duckdb on `spawn_blocking`. Also exports `query_tabular_with_duckdb` and `write_parquet_bytes`.
- `crates/manta-drivers/src/mongodb.rs`: official `mongodb` crate. Also has the shell-style MQL parser (`parse_mql_command`, `MqlCommand`).
- `crates/manta-drivers/src/redis.rs`: hand-written RESP2 client over TCP or TLS.
- `crates/manta-core/src/classifier/{mod,redis,mongo}.rs`: query read-only classifiers (`QueryClassifier`, `is_read_only_redis_tokens`). Several drivers use them.
- `crates/manta-drivers/src/{ssh,tls,profiles,cloud_auth,store}.rs`: connection plumbing. See `docs/features/connections.md`.

## Core types & functions
- `DriverAdapter`: async trait. Required methods: `engine`, `capabilities`, `list_databases`, `get_schema`, `fetch_page`, `execute_read`, `execute_write`, `apply_edits`, `close`.
- `DriverAdapter` defaulted methods: `referencing_keys` and `list_routines` return empty. `routine_definition`, `view_definition`, `apply_mutations`, `import_rows`, `import_sql` and `execute_script` return `MantaError::Unsupported`. `stream_read` falls back to `execute_read` and chunks the rows, and supports `ReadSource::Query` only.
- `DriverCapabilities`: `data_model`, `supports_schemas`, `supports_transactions`, `supports_explain`, `supports_cancel`, `supports_inline_edit`, `supports_pagination`.
- `DataModel`: `Tabular`, `Document` or `KeyValue`. Derived from the engine by `EngineKind::data_model`.
- `Value`: `Null`, `Bool`, `Int(i64)`, `Float(f64)`, `Text`, `Bytes`, `Json(serde_json::Value)`. This is the only cell type.
- `QueryResult`: `columns`, `rows`, `rows_affected`, `execution_time_ms`, `truncated`, `total_count`, `row_ids`.
- `PageRequest`: `object`, `limit`, `offset`, `sort: Vec<SortSpec>`, `filter: Option<String>` (raw SQL), and `include_row_id`.
- `SQLITE_ROWID_COL` (`__manta_rowid__`) and `PG_CTID_COL` (`__manta_ctid__`): synthetic aliases that carry the hidden row id in `row_ids`.
- `CellEdit`, `RowInsert`, `RowDelete`, `RowMutation`: inline edits keyed by `primary_key` pairs. `limit_one` applies to MySQL/MariaDB only.
- `RowImportPlan`, `ImportBatchMsg`, `RowImportProgress`, `RowImportOutcome`, `RowErrorPolicy`: streaming row import.
- `SqlStreamMsg`, `SqlChunk`, `SqlImportProgress`, `SqlImportOutcome`: streaming SQL file import.
- `ScriptRunResult`, `ScriptStatementOutcome`, `script_sql_preview`: multi-statement Query tab runs.
- `RoutineInfo`, `RoutineKind`, `RoutineDefinition`, `routine_matches`: sidebar routines (function, procedure, trigger, sequence, event, macro).
- `DriverFactory` / `DriverFuture`: `Arc<dyn Fn((ConnectionConfig, ResolvedSecrets)) -> Pin<Box<Future<Result<Arc<dyn DriverAdapter>>>>>>`.
- `DriverRegistry::{register, supports, get, connect}`: maps `EngineKind` to a factory. An unregistered engine gives `Unsupported`.
- `DriverProvider::driver(&str)`: implemented by `ConnectionManager`.
- `register_builtin_drivers(reg, ssh: Arc<SshTunnelManager>)`: wires every feature-enabled driver.
- `ConnectionManager::{new, test, is_connected, disconnect, retire, begin_maintenance}`, plus `TestOutcome`, `MaintenanceGuard` and `TEST_TIMEOUT` (20 s).
- `cancel::Executions::{begin, is_current, end, cancels_fired}` and `cancel::ExecGuard::{begin, finish}`.
- `sql_util`: `quote_ident`, `quote_qualified`, `build_page_sql(_in)`, `build_select_sql_in`, `build_edit_sql(_in)`, `build_insert_sql_in`, `build_delete_sql_in`, `build_batch_insert_sql_in`, `edit_bind_values`, `delete_bind_values`, `max_bind_params`, `batch_row_cap`, and the crate-private `strip_hidden_row_id`.

## How it works
1. Startup in `crates/manta-app/src/main.rs`:
   - Build `ConnectionStore` with `default_config_path()` and `KeyringSecretStore`.
   - Build `SshTunnelManager::with_default_paths(<data_dir>/manta)`.
   - Create `DriverRegistry::new()`, then call `register_builtin_drivers`.
   - Wrap the result as `Arc<ConnectionManager>`.
2. A caller invokes `ConnectionManager::driver(id)`:
   - If the id is in maintenance mode, return `Connection` ("temporarily unavailable during restore").
   - Otherwise take or create the `Slot`, an `Arc<SlotInner>` that holds a `OnceCell`.
   - `get_or_try_init` runs `spawn_blocking`, because the keyring blocks. Inside it, `store.get`, `store.resolve_secrets` and `profiles::resolve_effective_connection` run.
   - Maintenance is checked again, then `registry.connect` runs.
   - If `disconnect` ran during the connect, the new driver is closed and an error is returned.
   - If the connect failed, the empty slot is removed only when no other waiter holds it.
3. The engine factory calls `<Engine>Driver::connect(&cfg, &secrets, ssh)`:
   - Network engines call `ssh.open_for_connection(cfg, secrets, host, port)` to get an optional `ActiveTunnel`, then connect to `127.0.0.1:<tunnel.local_port()>`.
   - The driver owns the tunnel. Dropping the driver closes the tunnel.
   - Every driver checks the connection at connect time: `SELECT 1`, `PING`, `ping`, or `SELECT count(*) FROM sqlite_master`.
4. Reads (`execute_read`, `fetch_page`, `stream_read`) run under a read-only wrapper for each engine (see the table). `execute_write`, `apply_edits` and `apply_mutations` run as normal transactions.
5. Cancellation: the trait contract is "dropping the future cancels exactly that execution server-side".
   - Postgres/MySQL: `ExecGuard` registers `(backend pid or conn id -> seq)`. When dropped unfinished, it spawns a task that opens a side connection, checks `is_current(key, seq)`, then sends the cancel. Postgres uses `cancel_query_raw`; MySQL uses `KILL QUERY <id>`. `finish()` must be called on every completion path, including errors.
   - SQLite: `CancelOnDrop` sets an `AtomicBool`. A `progress_handler` checks the flag every `PROGRESS_STEPS` (1000) VM steps and aborts. The handler is installed only for the duration of `with_conn`.
   - DuckDB: `CancelOnDrop` sets the flag and calls `InterruptHandle::interrupt()`.
   - MSSQL, ClickHouse, MongoDB, Redis: `supports_cancel: false`.
6. Edits after a save: `ConnectionManager::retire(id)` removes the slot so the next `driver(id)` reconnects. A spawned task polls every `RETIRE_POLL` (200 ms) until no one holds the old driver, then calls `close()`. `disconnect(id)` closes immediately.
7. `begin_maintenance(id)` (SQLite restore):
   - Inserts the id into the maintenance set.
   - Removes the slot and waits for in-flight users, then closes the driver.
   - Waits for pending `retire` tasks.
   - Returns a `MaintenanceGuard`. Dropping the guard re-enables the connection.
8. `ConnectionManager::test(cfg, secrets)`:
   - For SQLite/DuckDB, if the file is missing but its parent directory exists, return `TestOutcome::FileMissing` without connecting, because connecting would create the file.
   - Otherwise resolve profiles, connect with the `TEST_TIMEOUT` limit, then close. The cache is not touched.

### Per-engine notes
| Engine | Struct / connect | Read-only enforcement | Caps (schemas/tx/cancel/inline edit) |
|---|---|---|---|
| SQLite | `SqliteDriver::connect_with_ssh(cfg, secrets, Some(ssh))`; `file_path` required, `:memory:` allowed | `read_only()`: `PRAGMA query_only=ON`, plus an authorizer that denies ATTACH/DETACH/transaction/savepoint and every PRAGMA except an introspection allowlist; `SQLITE_LIMIT_ATTACHED=0`; all undone after the read | no / yes / yes / yes |
| Postgres | `PostgresDriver::connect(cfg, secrets, ssh)`; pool per database, `RecyclingMethod::Clean`, 15 s connect, 30 s wait timeout | `BEGIN READ ONLY` -> `prepare` (rejects multi-statement) -> run -> `ROLLBACK` + `pg_advisory_unlock_all()`; the connection is discarded (`Conn.dirty`) unless the reset succeeded and the statement was plain | yes / yes / yes / yes |
| MySQL/MariaDB | `MySqlDriver::connect`; `PoolConstraints(0, 8)`, `reset_connection(true)`, `stmt_cache_size(0)`, `client_found_rows(true)` | `SET SESSION TRANSACTION READ ONLY` + `START TRANSACTION READ ONLY`, prepared statements only; `leave_read_only` disconnects on failure | no / yes / yes / yes |
| MSSQL | `MsSqlDriver::connect`; one `Mutex<Client>`, `USE [db]` before each call | `execute_read` wraps the query in `BEGIN TRANSACTION` ... `IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION` (no read-only mode exists) | yes / yes / no / yes |
| ClickHouse | `ClickHouseDriver::connect`; a new TCP/TLS connection per HTTP POST, `Connection: close`, 128 MiB response cap | `execute_read` sends the `readonly=1` URL parameter | no / no / no / no (`apply_edits` returns `Unsupported`; `apply_mutations` exists) |
| DuckDB | `DuckDbDriver::connect`; `enable_external_access(false)`, `enable_autoload_extension(false)` | `BEGIN TRANSACTION READ ONLY` ... `ROLLBACK`; a DuckDB schema is reported as a "database" | no / yes / yes / yes |
| MongoDB | `MongoDbDriver::connect`; `direct_connection(true)` when tunnelled; driver default db `admin` | `execute_read` rejects `!MqlCommand::is_read_only()`. Aggregate with `$out`/`$merge` is a write. `runCommand` is allowed only for an allowlist (ping, hello, dbStats, ...) | no / yes / no / yes |
| Redis | `RedisDriver::connect`; `AUTH [user] pass`, `SELECT n`, `PING`; databases `db0..dbN` | `execute_read` rejects commands outside `is_read_only_redis_command` | no / no / no / yes |

Type mapping to `Value`:
- SQLite: direct storage class; `Bool` is written as an integer.
- Postgres: reads use the text protocol, and `from_text` maps by `Type`: bool, int2/4/8/oid, float, json/jsonb, bytea `\x`; everything else becomes `Text`. Writes bind through `PgText`, which sends every value in text format so no client-side type knowledge is needed.
- MySQL: `from_my`. UInt values above `i64::MAX` become `Text`. Dates and times become `Text`. Binary charset (63) or BIT/GEOMETRY becomes `Bytes`. JSON becomes `Json`.
- MSSQL: `column_data_to_value`. Numeric and GUID values become `Text`; temporal values become formatted `Text`. Mutations are rendered as literals (`value_to_mssql_literal`, `N'..'`, `0x..`), not binds.
- ClickHouse: `json_to_value`. Int64/UInt64 arrive as JSON strings and are parsed to `Int`. Arrays and objects become `Json`.
- DuckDB: `from_duck`. HugeInt and UBigInt become `Int` or, on overflow, `Text`. Decimal becomes `Text`. Nested types become `Json`.

`sql_util` details:
- `quote_ident` quote characters: backticks for MySQL/MariaDB/ClickHouse, `[...]` for MSSQL, `"..."` for every other engine.
- Placeholders: `$n` for Postgres, `@Pn` for MSSQL, `?` for every other engine.
- A `Value::Null` in a WHERE key emits `IS NULL` and is skipped in `*_bind_values`. Bind order must match `edit_bind_values` / `delete_bind_values`.
- `build_page_sql_in` returns `(page_sql, count_sql)`. MSSQL uses `OFFSET .. FETCH NEXT`, with `ORDER BY (SELECT NULL)` when there is no sort.
- `max_bind_params`: MSSQL 2 000, SQLite 32 000, all others 60 000. `batch_row_cap` clamps rows so `rows * cols` stays within that limit.

## Persistence & config
- Drivers keep no state on disk, with one exception: remote SQLite writes a working copy to `std::env::temp_dir()/manta-remote-sqlite-<uuid>.db` (0600 on unix). `RemoteSqliteSync`'s `Drop` deletes the copy and its `-wal`/`-shm` files.
- Cargo features (`crates/manta-drivers/Cargo.toml`): the default is every engine except `sqlcipher`. `sqlite` and `sqlcipher` are mutually exclusive (`compile_error!` in `lib.rs`). The Cargo.toml comment says `sqlcipher` is not built or verified in CI.
- Without `sqlcipher`, a configured `sqlcipher_key` makes `apply_key` return `Unsupported`.
- TLS uses rustls 0.23 with the `ring` provider passed explicitly; there is no process-global provider (`tls::build_rustls_config`).

## Invariants & gotchas
- The read paths are layer 2 of the agent read defence. Do not replace `prepare` + read-only transaction with `simple_query` on Postgres or MySQL: the server-side multi-statement rejection is what stops `COMMIT` escapes.
- Postgres: any connection with unknown session state must stay `dirty` so it is dropped, not recycled. Simple-protocol fallbacks (EXPLAIN, SHOW) set `plain = false`.
- Postgres `execute_write` and SQLite `execute_write` reject statements that leave a transaction open (`OPEN_TRANSACTION_PROBE` / `is_autocommit`). They roll back and return `QueryRejected`.
- `ExecGuard::finish()` must run on every non-dropped path, or a finished query gets a spurious cancel. The cancel task must re-check `is_current` after opening the side channel, so a reused pooled connection is never cancelled.
- SQLite: one connection per driver, behind a std `Mutex`. The progress handler must be removed after each call (`progress_handler(0, None)`).
- DuckDB: `is_autocommit` is unreliable, so use `in_transaction()` (a `BEGIN` probe). External access is off on purpose; do not enable it, because it would let a read-only agent read local files.
- MSSQL reads roll back their transaction, which undoes a single misclassified write (`SELECT INTO`, DML). It is weaker than PG/MySQL: `simple_query` accepts batches, so `...; COMMIT; DELETE ...` escapes the rollback. Upstream classification remains the main guard. MSSQL `tls.ca_cert_path` and client certs are ignored; only `danger_accept_invalid_certs` maps to `trust_cert()`.
- MongoDB: the driver default database is `admin`, but `EngineKind::implicit_default_database` returns `test`.
- `build_edit_sql_in` rejects an empty `primary_key` with `QueryRejected`, because the statement would otherwise update every row. Keep that check.
- `PageRequest.filter` is raw SQL and cannot be bound. Run page queries only on read-only paths.
- New serde fields on `ColumnInfo`, `IndexInfo`, `PageRequest`, `QueryResult`, `CellEdit` and similar types must use `#[serde(default, skip_serializing_if = ...)]`. The tests assert backward-compatible JSON.
- `ResolvedSecrets` and `MantaError` debug output must stay redacted.
- The `mysql` driver reports `cfg.engine`, so the same struct serves both MySQL and MariaDB.

## Tests
- Unit tests live inline (`#[cfg(test)]`) in each driver, plus in `manta-core` `driver.rs` and `connection.rs`.
- Integration tests are in `crates/manta-drivers/tests/`:
  - SQLite (no external services): `sqlite_cancel`, `sqlite_fk`, `sqlite_import`, `sqlite_mutations`, `sqlite_routines`, `sqlite_script`, `sqlite_stream`, `sqlite_store_manager`.
  - `duckdb`: in-process.
  - `ssh_tls`: in-process SSH server and TLS on loopback; keys are generated at runtime.
  - `connection_groups`: store group persistence.
  - `pg_mysql`: unit tests always run. Live tests are `#[ignore]` and need `MANTA_TEST_PG_URL` / `MANTA_TEST_MYSQL_URL`. `MANTA_TEST_MYSQL_ENGINE=mariadb` switches the MySQL tests to MariaDB.
- Commands:
  - `cargo test -p manta-drivers`
  - `cargo test -p manta-core`
  - Live: start the containers with `docker compose -f docs/superpowers/bug-hunt/env/docker-compose.yml up -d`, then:
    ```
    MANTA_TEST_PG_URL=postgres://manta:manta@127.0.0.1:15432/bughunt \
    MANTA_TEST_MYSQL_URL=mysql://root:manta@127.0.0.1:13306/bughunt \
    cargo test -p manta-drivers --test pg_mysql -- --ignored
    ```
  - MariaDB: port 13307 with `MANTA_TEST_MYSQL_ENGINE=mariadb`.
- The compose file also starts ClickHouse (18123), MSSQL (11433), Redis (16379) and Mongo (27018). No integration test in `crates/manta-drivers/tests` targets those four; their coverage is the inline unit tests.

## Common changes
- **Add a trait method:** add it to `DriverAdapter` with a default body that returns `Unsupported` or empty, so the other drivers still compile. Override it per engine. Add a `Mock` test in `driver.rs` for the default.
- **Change value mapping:** edit `from_sql` / `from_text` / `from_my` / `column_data_to_value` / `json_to_value` / `from_duck`. Edit the reverse direction too (`to_sql`, `PgText`, `to_my`, `to_duck`, the literal renderers).
- **New SQL builder:** put it in `sql_util.rs`. Branch on `EngineKind` for quoting and placeholders, and return a matching `*_bind_values` helper.
- **Make an engine cancellable:** see the `cancel.rs` contract, then set `supports_cancel: true`.

### Adding a new engine (checklist)
1. `manta-core/src/connection.rs`: add an `EngineKind` variant, and arms in `data_model`, `short_badge` and `implicit_default_database`. Update the `engine_kind_short_badges_are_non_empty` test.
2. `manta-drivers/Cargo.toml`: add a feature with optional deps, and add it to `default` if appropriate.
3. `manta-drivers/src/<engine>.rs`: write `pub struct XDriver` with `connect(cfg, secrets, ssh: Arc<SshTunnelManager>)`. Inside it:
   - call `ssh.open_for_connection` and hold the `ActiveTunnel`;
   - call `build_rustls_config` when `cfg.tls.enabled`;
   - add a connect timeout (15 s convention) and a liveness check.
4. Implement `DriverAdapter`:
   - honest `DriverCapabilities`;
   - a read-only `execute_read` (refuse writes server-side or by allowlist);
   - `fetch_page` using `sql_util` or an equivalent;
   - `apply_edits` that returns `Unsupported` if inline edit is not possible;
   - `close` that drops pools and tunnels.
5. `manta-drivers/src/lib.rs`: add a `#[cfg(feature)] pub mod` and a `reg.register(...)` block in `register_builtin_drivers`. Add the feature to the `cfg_attr(not(any(...)))` list.
6. `sql_util.rs`: add quoting and placeholder rules if the engine is SQL and differs from the defaults (`"` and `?`). Also set `max_bind_params`.
7. App side:
   - `form.rs`: `PROFILES` (array length is 9; bump it), `form_kind`, `default_port`, `engine_label`.
   - `connection_url.rs`: the scheme match in `parse_connection_url`, `url_scheme`, and the `UrlError::Unsupported` text.
   - `connection_dialog.rs`: tabs.
   - `connection_org.rs`: fingerprint (`is_file_engine`).
   - Optional: `connection_import::map_supported_engine` and `cloud_auth::map_rds_engine`.
   - `store::applicable_secrets` if the engine is file-based.
8. `profiles::resolve_effective_connection`: the AWS IAM default port falls back to 5432 for non-MySQL engines; adjust it if the new engine supports IAM.
9. Tests: inline unit tests for value mapping and SQL. Add a docker service to `docs/superpowers/bug-hunt/env/docker-compose.yml` and an `#[ignore]` live test driven by an env-var URL.
