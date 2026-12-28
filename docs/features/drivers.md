# Drivers

The driver layer turns a saved `ConnectionConfig` plus `ResolvedSecrets` into a live `Arc<dyn DriverAdapter>` for one of 24 engines (SQLite/SQLCipher, PostgreSQL, MySQL, MariaDB, MSSQL, ClickHouse, DuckDB, Amazon Redshift, Apache Doris, StarRocks, QuestDB, Trino, Presto, Apache Druid, Apache Pinot, Snowflake, Google BigQuery, Databricks SQL, Amazon Athena, MongoDB, Redis, Valkey, KeyDB, Dragonfly). All 14 Analytics engines, MongoDB and the four key-value engines are at `ReleaseStatus::ReleaseComplete` with zero `DialectSupport::Todo` entries across all 6 domain dialect resolvers. The trait and its result types are defined in `manta-core`. The implementations, the per-connection driver cache (`ConnectionManager`), cancel-by-drop helpers, and SQL builders are in `manta-drivers`. The UI and the agent bridge both get drivers through `DriverProvider::driver(connection_id)`.

## Key files
- `crates/manta-core/src/driver.rs`: `DriverAdapter` trait, `DriverRegistry`, `DriverProvider`, the `Value` cell type, and the schema, result, mutation and import message types.
- `crates/manta-core/src/connection.rs`: `EngineKind` (`ALL`, `spec()`, plus `data_model`, `short_badge`, and `implicit_default_database` delegating to `spec()`), `ConnectionConfig` and `ResolvedSecrets`.
- `crates/manta-core/src/engine_spec.rs`: `EngineSpec`, `SqlSyntaxSpec`, `EngineFeatures`, `ReleaseStatus` (`ReleaseComplete` / `InProgress`), and `DialectSupport<T>` (`Supported` / `NotApplicable` / `Todo`).
- `crates/manta-core/src/error.rs`: `MantaError` / `Result`. `Debug` is hand-written so it never prints the raw SSH host key.
- `crates/manta-drivers/src/lib.rs`: `register_builtin_drivers`, which registers one factory per enabled cargo feature.
- `crates/manta-drivers/src/manager.rs`: `ConnectionManager`, the cache of one driver per connection id. Also holds test-connect, retire and maintenance mode.
- `crates/manta-drivers/src/cancel.rs`: `Executions` / `ExecGuard`, server-side cancel when a future is dropped. Used by Postgres and MySQL only.
- `crates/manta-drivers/src/sql_util.rs`: identifier quoting, page, select, edit, insert, delete and batch-insert SQL builders, and bind-order helpers, all driven by `EngineKind::spec().sql` (`SqlSyntaxSpec`).
- `crates/manta-drivers/src/sqlite.rs`: rusqlite on `spawn_blocking` with one connection. Also covers remote SQLite over SSH (download, then upload after writes).
- `crates/manta-drivers/src/postgres.rs`: `deadpool_postgres`, with one pool per database created lazily (`POOL_SIZE` = 8). Also serves `Redshift` (5439, `dev`, AWS IAM via `GetClusterCredentials`/`GetCredentials`) and `QuestDb` (8812, `qdb`, `admin`, simple-protocol reads) via `PostgresFlavor`.
- `crates/manta-drivers/src/mysql.rs`: `mysql_async` pool. Serves `MySql`, `MariaDb`, `Doris` (9030), and `StarRocks` (9030) via `MySqlFlavor`.
- `crates/manta-drivers/src/mssql.rs`: `tiberius` (TDS 7.3+) with a single `Mutex<Client>`.
- `crates/manta-drivers/src/clickhouse.rs`: hand-written HTTP/1.1 client using `JSONCompact` output.
- `crates/manta-drivers/src/http.rs`: shared pure-Rust `MantaHttpClient` (`reqwest` + `rustls`/`ring`), tunnel SNI resolution, `AsyncJobPoller`, and `AsyncCancelGuard`.
- `crates/manta-drivers/src/trino_presto.rs`: shared Trino/Presto HTTP v1 driver (`POST /v1/statement`, `nextUri` polling, `DELETE nextUri` cancel-on-drop, `X-Trino-*` / `X-Presto-*` headers).
- `crates/manta-drivers/src/druid.rs`: Apache Druid HTTP SQL driver (`POST /druid/v2/sql`, `DELETE /druid/v2/sql/<sqlQueryId>` cancel-on-drop, `INFORMATION_SCHEMA` introspection).
- `crates/manta-drivers/src/pinot.rs`: Apache Pinot broker HTTP SQL driver (`POST /query/sql`) with optional controller REST (`GET /tables`, `GET /tables/{name}/schema`) discovery and `SHOW TABLES` fallback.
- `crates/manta-drivers/src/snowflake.rs`: Snowflake dual-transport driver (SQL REST API v2 `/api/v2/statements` for Key-Pair JWT/PAT/OAuth2 PKCE, plus session/query v1 for ExternalBrowser SSO/Password) with cancel-on-drop.
- `crates/manta-drivers/src/bigquery.rs`: Google BigQuery REST v2 driver (`jobs.query`, free `tabledata.list` browsing, `DriverAdapter::explain_query` for free `dryRun` and `queryPlan` stages, Service Account JSON / Google ADC / OAuth2 PKCE).
- `crates/manta-drivers/src/databricks.rs`: Databricks SQL Statement Execution API driver (`/api/2.0/sql/statements`, `INLINE` + `EXTERNAL_LINKS`, PAT / OAuth M2M / U2M PKCE).
- `crates/manta-drivers/src/athena.rs`: Amazon Athena SigV4 JSON-RPC driver (`StartQueryExecution` / `GetQueryExecution` / `GetQueryResults` / `StopQueryExecution`, `ListTableMetadata` introspection).
- `crates/manta-drivers/src/duckdb.rs`: embedded duckdb on `spawn_blocking`. Also exports `query_tabular_with_duckdb` and `write_parquet_bytes`.
- `crates/manta-drivers/src/mongodb.rs`: official `mongodb` crate (`rustls-tls`, `dns-resolver`). Supports `EngineOptions::MongoDb` (SRV `mongodb+srv://`, multi-host seedlists, `authSource`, `replicaSet`, `readPreference`), lossless Canonical Extended JSON `fetch_page` with projection, field-level `$set`/`$unset` patches and `replace_one` via `apply_mutations`, cursor-based `stream_read`/`import_rows`, and the shell-style MQL parser (`parse_mql_command`, `MqlCommand`).
- `crates/manta-drivers/src/redis/`: `redis` crate (RESP2) over Manta's own TCP, TLS and tunnel. `connect.rs` holds `Connector` (dial, Sentinel), `Server` (shared connections and retries of one server) and `resolve_primary` (for the CLI tab), `cluster.rs` holds `Pool` (one `Server`, or a `Cluster` of them) with the slot map and the routing of commands, `reply.rs` turns replies into tables and hides secrets, `scan.rs` scans keys and reads values in pages (`kv_scan`, `kv_read`, `kv_describe` without the value, and the values for `fetch_page` and `stream_read`), `apply.rs` writes (`kv_apply`, `kv_delete`, `kv_dump`, `kv_restore`, `apply_mutations`), `mod.rs` is the adapter.
- `crates/manta-core/src/classifier/{mod,redis,mongo}.rs`: query read-only classifiers (`QueryClassifier`, `is_read_only_redis_tokens`), dispatched via `EngineSpec::classifier` (`ClassifierKind`), exhaustive `SqlParserDialectKind`, and `SqlSyntaxSpec::extra_dangerous_functions`. Several drivers use them.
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
   - Trino / Presto / Druid: `AsyncCancelGuard` dispatches a best-effort `DELETE <nextUri>` (Trino/Presto) or `DELETE /druid/v2/sql/<sqlQueryId>` (Druid) when the future is dropped before completion.
   - MSSQL, ClickHouse, Pinot, MongoDB and the key-value engines: `supports_cancel: false`.
6. Edits after a save: `ConnectionManager::retire(id)` removes the slot so the next `driver(id)` reconnects. A spawned task polls every `RETIRE_POLL` (200 ms) until no one holds the old driver, then calls `close()`. `disconnect(id)` closes immediately. `driver_and_settings(id)` also returns the settings that the driver was opened with. A write to a key-value database compares them with the ones that the user sees (`keyvalue::driver_for`), so that it cannot reach a server that the settings no longer name.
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
| Redshift | `PostgresDriver` (`PostgresFlavor::Redshift`), port `5439`, default db `dev`; optional `EngineOptions::Redshift` AWS IAM (`GetClusterCredentials` / Serverless `GetCredentials`) | `QueryClassifier` (`RedshiftSqlDialect`, blocks `unload`/`copy`/`pg_*_backend`) + `BEGIN READ ONLY` -> `prepare` -> `ROLLBACK` (skips `pg_advisory_unlock_all()`, `RecyclingMethod::Custom("SELECT 1")`) | yes / yes / yes / no |
| QuestDB | `PostgresDriver` (`PostgresFlavor::QuestDb`), port `8812`, default db `qdb`, default user `admin`; `tables()`/`table_columns()` introspection, `LIMIT lo, hi` pagination | `QueryClassifier` (`PostgreSqlDialect` + `backup`/`copy` blocklist) single-statement read check + simple query protocol (no `BEGIN READ ONLY`) | no / no / no / no |
| MySQL/MariaDB | `MySqlDriver::connect`; `PoolConstraints(0, 8)`, `reset_connection(true)`, `stmt_cache_size(0)`, `client_found_rows(true)` | `SET SESSION TRANSACTION READ ONLY` + `START TRANSACTION READ ONLY`, prepared statements only; `leave_read_only` disconnects on failure | no / yes / yes / yes |
| Doris / StarRocks | `MySqlDriver` (`MySqlFlavor::{Doris, StarRocks}`), port `9030`, default user `root`; skips `COM_RESET_CONNECTION`, filters `__internal_schema`/`_statistics_` | `QueryClassifier` (`MySqlDialect` + `export`/`outfile`/`s3`/`hdfs`/`broker_load`) + text protocol (`COM_QUERY`) reads | no / no / yes / no |
| MSSQL | `MsSqlDriver::connect`; one `Mutex<Client>`, `USE [db]` before each call | `execute_read` wraps the query in `BEGIN TRANSACTION` ... `IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION` (no read-only mode exists) | yes / yes / no / yes |
| ClickHouse | `ClickHouseDriver::connect`; a new TCP/TLS connection per HTTP POST, `Connection: close`, 128 MiB response cap | `execute_read` sends the `readonly=1` URL parameter | no / no / no / no (`apply_edits` returns `Unsupported`; `apply_mutations` exists) |
| Trino / Presto | `TrinoPrestoDriver::connect` (`TrinoPrestoFlavor::{Trino, Presto}`), port `8080`; `POST /v1/statement` + `nextUri` polling, `EngineOptions::TrinoPresto` (`catalog`, `schema`, `auth_mode`) | `QueryClassifier` (`SqlParserDialectKind::Trino`, blocks `system.query`, `kill_query`, `flush_metadata_cache`, `register_table`, `unregister_table`, `unload`) | yes / no / yes / no |
| Druid | `DruidDriver::connect`, port `8888`, default db `druid`; `POST /druid/v2/sql` (`resultFormat: "array"`, `header`/`sqlTypesHeader`), `EngineOptions::Druid` (`auth_mode`) | `QueryClassifier` (`SqlParserDialectKind::Generic`, blocks `extern`, allows `EXPLAIN PLAN FOR`) + `sqlQueryId` cancellation | no / no / yes / no |
| Pinot | `PinotDriver::connect`, port `8099`, default db `default`; broker `POST /query/sql` + optional controller REST (`EngineOptions::Pinot { controller_url, auth_mode }`) | `QueryClassifier` (`SqlParserDialectKind::Generic`, allows `EXPLAIN PLAN FOR`); broker SQL endpoint is read-only (`execute_write` / `import_sql` return `Unsupported`) | no / no / no / no |
| Snowflake | `SnowflakeDriver::connect`, port `443`, `CloudFormSpec`, dual-transport (REST v2 `/api/v2/statements` + session v1 for ExternalBrowser SSO/Password) | `QueryClassifier` (`SqlParserDialectKind::Snowflake`, blocks `system$*`/`call`/`copy`/`put`/`get`/`remove`) + cancel-on-drop | yes / no / yes / no |
| BigQuery | `BigQueryDriver::connect`, port `443`, `CloudFormSpec`, REST v2 + free `tabledata.list` browsing + `explain_query` (`dryRun` / `queryPlan`) | `QueryClassifier` (`SqlParserDialectKind::BigQuery`, blocks `external_query`/`export`/`load`/`execute`/`call`/`assert`) + cancel-on-drop | no / no / yes / no |
| Databricks | `DatabricksDriver::connect`, port `443`, `CloudFormSpec`, Statement Execution API (`INLINE` + `EXTERNAL_LINKS`) | `QueryClassifier` (`SqlParserDialectKind::Databricks`, blocks `copy`/`optimize`/`vacuum`/`restore`/`fsck`/`call`/`execute`) + cancel-on-drop | yes / no / yes / no |
| Athena | `AthenaDriver::connect`, port `443`, `CloudFormSpec`, AWS SigV4 JSON-RPC 1.1 (`ListTableMetadata`, skips `COUNT(*)`) | `QueryClassifier` (`SqlParserDialectKind::Trino` + `unload`/`msck`) + `StopQueryExecution` cancel-on-drop | no / no / yes / no |
| DuckDB | `DuckDbDriver::connect`; `enable_external_access(false)`, `enable_autoload_extension(false)` | `BEGIN TRANSACTION READ ONLY` ... `ROLLBACK`; a DuckDB schema is reported as a "database" | no / yes / yes / yes |
| MongoDB | `MongoDbDriver::connect`; `EngineOptions::MongoDb` (`use_srv`, `additional_hosts`, `auth_source`, `replica_set`, `read_preference`); `direct_connection(true)` when tunnelled; driver default db `admin` | `execute_read` rejects `!MqlCommand::is_read_only()` (aligned with `classifier::mongo`). Aggregate with `$out`/`$merge` is a write even with `.explain(...)`. `runCommand`/`adminCommand` are restricted to read-only allowlists (`ping`, `hello`, `serverStatus`, `currentOp`, `dbStats`, `validate` without `repair: true`, ...) | no / yes / no / yes (`$set`/`$unset` + `replace_one`, `stream_read`, `import_rows`, `explain`) |
| Redis, Valkey, KeyDB, Dragonfly | `RedisDriver::connect` for all four; `AUTH [user] pass`, `SELECT n`, `CLIENT SETNAME manta` (a refusal is ignored), `PING`; databases `db0..dbN`; one multiplexed connection per database, opened on first use; 15 s connect, 60 s response timeout; with Sentinel, the server comes from `Connector::open_primary`; with Cluster, from the slot map of `Cluster`, and the only database is `db0` | `execute_read` rejects commands outside `is_read_only_redis_command` | no / no / no / yes |

Type mapping to `Value`:
- SQLite: direct storage class; `Bool` is written as an integer.
- Postgres: reads use the text protocol, and `from_text` maps by `Type`: bool, int2/4/8/oid, float, json/jsonb, bytea `\x`; everything else becomes `Text`. Writes bind through `PgText`, which sends every value in text format so no client-side type knowledge is needed.
- MySQL: `from_my`. UInt values above `i64::MAX` become `Text`. Dates and times become `Text`. Binary charset (63) or BIT/GEOMETRY becomes `Bytes`. JSON becomes `Json`.
- MSSQL: `column_data_to_value`. Numeric and GUID values become `Text`; temporal values become formatted `Text`. Mutations are rendered as literals (`value_to_mssql_literal`, `N'..'`, `0x..`), not binds.
- ClickHouse: `json_to_value`. Int64/UInt64 arrive as JSON strings and are parsed to `Int`. Arrays and objects become `Json`.
- Trino / Presto: typed column mapping (`bigint`/`integer`/`smallint`/`tinyint` -> `Int`, `double`/`real` -> `Float`, `boolean` -> `Bool`, `varbinary` base64 -> `Bytes`, `json`/`array`/`map`/`row` -> `Json`, `decimal`/`date`/`timestamp`/`varchar`/`uuid` -> `Text`).
- Druid: `sqlTypesHeader` + `array` row mapping (`BIGINT`/`INTEGER` -> `Int`, `DOUBLE`/`FLOAT` -> `Float`, `BOOLEAN` -> `Bool`, `COMPLEX<json>`/`ARRAY` -> `Json`, timestamps/strings -> `Text`).
- Pinot: `resultTable.dataSchema.columnDataTypes` mapping (`INT`/`LONG` -> `Int`, `FLOAT`/`DOUBLE` -> `Float`, `BOOLEAN` -> `Bool`, `BYTES` hex -> `Bytes`, `JSON`/`*_ARRAY` -> `Json`, `BIG_DECIMAL`/`TIMESTAMP`/`STRING` -> `Text`).
- Snowflake: `decode_snowflake_value` (`FIXED`/`NUMBER`/`DECIMAL`/`INT*` with scale 0 -> `Int` or `Text` on overflow/scale > 0, `REAL`/`FLOAT*`/`DOUBLE` -> `Float`, `BOOLEAN` -> `Bool`, `BINARY`/`VARBINARY` hex -> `Bytes`, `VARIANT`/`OBJECT`/`ARRAY`/`JSON` -> `Json`, `DATE`/`TIME`/`TIMESTAMP*` epoch values -> formatted `Text`).
- BigQuery: `decode_bq_cell` (`INTEGER`/`INT64` -> `Int`, `FLOAT`/`FLOAT64` -> `Float`, `BOOLEAN`/`BOOL` -> `Bool`, `BYTES` base64 -> `Bytes`, `REPEATED`/`RECORD`/`STRUCT`/`JSON` -> `Json`, `NUMERIC`/`BIGNUMERIC`/temporal/strings -> `Text`).
- Databricks: `decode_cell` (`BYTE`/`SHORT`/`INT`/`LONG`/`BIGINT` -> `Int`, `FLOAT`/`REAL`/`DOUBLE` -> `Float`, `BOOLEAN`/`BOOL` -> `Bool`, `BINARY` base64 -> `Bytes`, `ARRAY`/`MAP`/`STRUCT`/`VARIANT` -> `Json`, `DECIMAL`/`STRING`/temporal -> `Text`).
- Athena: `decode_athena_cell` (`tinyint`/`smallint`/`int`/`bigint` -> `Int`, `float`/`real`/`double` -> `Float`, `boolean`/`bool` -> `Bool`, `varbinary`/`binary` -> `Bytes`, `json` -> `Json`, `decimal`/temporal/strings -> `Text`).
- DuckDB: `from_duck`. HugeInt and UBigInt become `Int` or, on overflow, `Text`. Decimal becomes `Text`. Nested types become `Json`.

`sql_util` details (driven by `EngineKind::spec().sql` / `SqlSyntaxSpec`):
- `quote_ident` quote characters (`IdentQuoteStyle`): backticks (`Backtick`) for MySQL/MariaDB/ClickHouse/Doris/StarRocks/BigQuery/Databricks, `[...]` (`Bracket`) for MSSQL, `"..."` (`DoubleQuote`) for every other engine (including Redshift, QuestDB, Trino, Presto, Druid, Pinot, Snowflake, and Athena).
- Placeholders (`BindParamStyle`): `$n` (`DollarNumbered`) for Postgres/Redshift/QuestDB, `@Pn` (`AtPNumbered`) for MSSQL, `?` (`QuestionMark`) for every other engine (including Doris and StarRocks).
- A `Value::Null` in a WHERE key emits `IS NULL` and is skipped in `*_bind_values`. Bind order must match `edit_bind_values` / `delete_bind_values`.
- `build_page_sql_in` (`PaginationStyle`) returns `(page_sql, count_sql)`. MSSQL (`OffsetFetch`) uses `OFFSET .. FETCH NEXT`, with `ORDER BY (SELECT NULL)` when there is no sort.
- `max_bind_params`: MSSQL 2 000, SQLite 32 000, all others 60 000. `batch_row_cap` clamps rows so `rows * cols` stays within that limit.

### `EngineSpec`, domain dialects & security blocklist architecture
- **`EngineSpec` (`crates/manta-core/src/engine_spec.rs`)**: Single declarative table returned by `EngineKind::spec(self)`. Holds static form/URL metadata (`label`, `short_badge`, `category`, `aliases`, `form_kind`, `default_port`, `url_schemes`), namespace fields (`uses_schema_namespace`, `default_schema`, `implicit_default_database`), `filter_syntax`, optional `SqlSyntaxSpec`, `EngineFeatures`, and `ReleaseStatus` (`ReleaseComplete` | `InProgress`). `EngineKind::ALL` defines picker order (`form::PROFILES` and `connection_url` read directly from it).
- **`DialectSupport<T>`**: 3-state registration (`Supported(&'static T)`, `NotApplicable(&'static str)`, `Todo(&'static str)`). Never conflate `NotApplicable` (architecturally/model-impossible) with `Todo` (unimplemented gap).
- **6 domain dialect resolvers in `crates/manta-app/src/`** (each an exhaustive `match EngineKind` with zero `_ =>` wildcards, checked for exact parity against `EngineSpec.features` and the `ReleaseStatus::ReleaseComplete` zero-`Todo` gate by `crates/manta-app/tests/engine_registry_contract.rs`):
  1. `explain::explain_dialect` (`crates/manta-app/src/explain/dialect.rs`) -> `DialectSupport<dyn ExplainDialect>`
  2. `server_dashboard::dashboard_dialect` (`crates/manta-app/src/server_dashboard/dialect.rs`) -> `DialectSupport<dyn DashboardDialect>`
  3. `backup::backup_dialect` (`crates/manta-app/src/backup/dialect.rs`) -> `DialectSupport<dyn BackupDialect>`
  4. `backup::interactive_cli_dialect` (`crates/manta-app/src/backup/dialect.rs`) -> `DialectSupport<dyn InteractiveCliDialect>`
  5. `ddl::ddl_dialect` (`crates/manta-app/src/ddl/mod.rs`) -> `DialectSupport<dyn DdlDialect>` (unifies `schema_edit` and `compare`)
  6. `transfer::type_mapper` (`crates/manta-app/src/transfer.rs`) -> `DialectSupport<dyn TypeMapper>` (`O(N)` `CanonicalType` pipeline)
- **Classifier security inheritance (`crates/manta-core/src/classifier/mod.rs`)**: `QueryClassifier::classify` dispatches on `EngineSpec::classifier` (`ClassifierKind`). For `ClassifierKind::Sql`, `dialect_for_kind` and `function_effect` match exhaustively on `SqlSyntaxSpec::parser_dialect` (`SqlParserDialectKind`), then check `SqlSyntaxSpec::extra_dangerous_functions`. Wire-compatible engines automatically inherit their parent dialect's dangerous-function blocklist, while adding a new `SqlParserDialectKind` triggers compiler-enforced security review.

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
- Redis: `Server::read` sends a command once more when the connection drops, but not after a timeout. `Server::write` and `Server::write_pipe` never send twice: the error says the result is unknown. Session state (`WATCH`, `MULTI`) belongs on a `Pool::dedicated` connection only.
- Redis: a read that its caller drops before the reply comes makes the pool forget the shared connection, so the next command dials instead of waiting behind it. A dropped write keeps its connection. On a new one, the next write could overtake it. TCP keepalive closes an idle connection about 30 s after the server went silent.
- Redis: servers repeat the arguments of a command that they do not know, so `AUTH` errors show only the texts in `LOGIN_REFUSALS`. Do not map an `AUTH` error with `redis_error`.
- Redis Sentinel: `Connector::open` asks for the primary each time it opens a connection, so also for every `Pool::dedicated`. Host and Port come first, then `extra_nodes`, 5 s each. The server that they name gets 10 s, and everything together 17 s (`LIMITS`), so that the full error comes before the 20 s of Test connection. The error names each Sentinel, what it answered, and those that were not asked because the time was up. The server must answer `master` to `ROLE` on the connection that is then used. If a Sentinel named a server but none could be used, the whole list is asked once more after 1 s, unless the first round took more than 3 s. A login that the primary refuses is returned at once when connecting. With an open connection, the next Sentinel is asked, because the server may belong to another group. The error names the server.
- Redis Sentinel: after a failover, the old primary accepts writes for about 10 s more (measured on Redis 8.12) and then throws them away. So `Server::at_primary` asks the Sentinel that named the server before each write on an open connection. If that Sentinel is gone, it asks the others. As long as one names the same primary, the connection stays, because the next write could overtake a dropped one on a new connection. If no Sentinel answers, every write is refused although the connection works, and the error says that nothing was written and why. Reads go on. If the primary changed, nothing is sent and `not_primary()` tells the user to refresh and try again. The next command goes to the new primary. Writes from the second before Sentinel changes its answer, or that no replica had yet, can still be lost. Only the servers can prevent that (`min-replicas-to-write`).
- Redis Sentinel: `mymaster` is the usual name, so a Sentinel left in a copied connection can name the primary of other servers. `Server::open` therefore accepts a server at a new address only if it continues the data of the one in use: its `master_replid2` (after the takeover) or `master_replid` in `INFO replication` must be the `master_replid` that Manta remembers in `InUse`. Otherwise, or if an ID cannot be read, the next Sentinel is asked, and if none leads to a fitting server, the error names both and asks the user to check the list and connect again. The new server gets nothing but the login, `CLIENT SETNAME`, `ROLE` and `INFO replication`. Reads go on at the old server while its connection is open. `INFO replication` is sent together with `ROLE` on each new connection, and once a minute along with another command, because a primary takes a new ID when it gets its first replica or was without one for `repl-backlog-ttl`. A server at the known address is always accepted, because a restart changes the ID. Not covered: servers that were started with a copy of the RDB file (Redis 8 then tells the old ID as `master_replid2`). Two failovers in a row before the next command give the error too. So does a failover after an idle time: a promoted primary that is without a replica for longer than `repl-backlog-ttl` (1 hour by default) loses `master_replid2`, so nothing shows any more that it continues the data, and the user has to connect again.
- Redis Sentinel: a job of several writes can cross a failover without an error. If the old primary closes the connection, any read (`kv_restore` starts with `TIME`) opens one to the new primary, and the next write finds nothing wrong. Such a job must remember `kv_primary` before its first change and compare it after each step (`keyvalue::check_primary`), as a restore and a delete by pattern do. It is `None` without Sentinel. A backup compares it at the end, and `stream_keys` compares the server after each page. A failover to another server and back between two steps is not noticed.
- Redis Sentinel: a `READONLY` reply, also inside `EXECABORT`, means that the server was demoted. `after_demotion` forgets the shared connections. The write is not sent again. A pipeline of which only a part got `READONLY` returns its replies, so that the caller can count.
- Redis: the position of a `SCAN` or `HSCAN` means nothing in another server process, also not after a restart of the same server: keys would be left out of a list, a backup, a delete or an export. So `next_cursor` ends with `@` and the `run_id` of the process (`connect::Process`), which each new connection asks for with `INFO server`. An address alone does not name a server, because a proxy or a failover can lead it to another one. If another process answers, `kv_scan` says `restart: true`, and `kv_read` and an export fail with `other_server()` or `scan_broken()`. A user who may not run `INFO` has no ID, so each new connection counts as another process.
- Redis: `kv_server_changes` goes up each time that another process answers than before. A job of several steps, such as a backup or a delete by pattern, compares it at the end and scans again, because the last step may have gone to a process that lacks some keys or has more. `Restarts::MOST` (200) ends a job that never comes to an end.
- Redis: `close` also stops a connection that is being opened, and `was_closed()` refuses each later command. Otherwise a job that still holds the old driver would dial the old server again.
- Redis: a reply must arrive as a whole within the 60 s limit, however large it is. Over a slow line, a very large value cannot be read or saved: a `DUMP` of 20 MB at 250 kB/s fails after 60 s, each time. Commands that wait behind it on the same connection fail too. There is always an error, but a backup of a database with such a key never succeeds over that line. Run Manta nearer to the server for such a backup.
- Redis: a database name is `N` or `dbN`, and an empty name is database 0. `parse_db_index` refuses any other name. Taking database 0 instead would show and change the wrong keys.
- Redis Sentinel and Cluster: the CLI tab starts at the first node of the settings that answers, or at the primary that the first Sentinel that answers names (`resolve_primary`), without comparing it with the open connection.
- Redis Sentinel: `sentinel_uses_auth` sends the user and password to the Sentinels too. TLS applies to Sentinels and servers alike, and the certificate must fit the address that Sentinel gave.
- Redis Cluster: Manta connects to the nodes itself. The cluster client of the `redis` crate is not used, because it brings its own TLS setup and its own retries of writes. Only `cluster_routing::Slot` (CRC16) comes from there. The first slot map is that of the first node that answers: Host and Port first, then `extra_nodes`, with the time limits of Sentinel (5 s each, 17 s in all). A node that announces no host, or `?`, is the one that was asked. A server without cluster mode gets an error that says to choose Standalone, and an announced address that cannot be reached is named with a hint. Tunnels and other databases than 0 are refused.
- Redis Cluster: a node that is cut off from the others keeps its old slot map, so one answer is never enough. `view_from` asks a node for `CLUSTER NODES` and then `CLUSTER SLOTS` (a move that ends in between is in the second reply), and `Cluster::look` asks all primaries and those that they name. The view with the highest config epoch among the nodes with slots counts, and `Cluster::keep` never replaces a map by an older one, unless all nodes agree about it because the cluster was set up again. Without the right to run `CLUSTER NODES`, connecting and commands with a key still work, but scans, `kv_primary` and writes for every primary are refused, and the error names the right. Compare nodes of the two replies by ID only: with `cluster-preferred-endpoint-type`, `CLUSTER SLOTS` tells host names or no host, and `CLUSTER NODES` still tells addresses. Commands go to the addresses of `CLUSTER SLOTS`.
- Redis Cluster: when connecting, the first node of the settings that answers decides which cluster is open. After that, an answer counts only if it is about the same cluster (`Views::sort_out`), because a node of the settings can belong to another one, for example in a copied connection, or an address can have a new owner. Answers that share a node ID are about the same cluster, and the one with the most IDs of the slot map in use is the one that is open. If no answer has a known ID, the one that the known primaries give at their old addresses counts: somebody has set up the cluster again. All known primaries must answer for that. Nodes of another cluster get no command but the question for their slots. They stop a write for every primary, and the error names one of them. Reads and commands with a key go on. If only such nodes answer, it is an error, and the user has to connect again. Not covered: two clusters with the same node IDs, for example after the volumes of one were copied, and a known address that belongs to another cluster while no other known primary answers. If nodes of the open cluster still name such an address, trying again does not help, and the error says so.
- Redis Cluster: a node keeps its ID when it leaves a cluster (`CLUSTER RESET SOFT`, which `redis-cli --cluster del-node` sends), so the cluster that it joins knows one ID of the open one. Therefore the view of the node that `MOVED` names is used alone only if it knows more than half of the IDs in the slot map (`View::knows_most`). Otherwise all primaries are asked (`Cluster::views`). If a known primary is silent, the answers count only if one knows more than half of the IDs, or half of them as nodes that serve slots (`View::stands_for`). Otherwise the nodes of the settings are asked too, and without a better answer it is an error. When a node has left, a write for every primary is refused once, and the next try uses the new map, unless the node is in the settings. Not covered: a node that got slots in its new cluster accepts a command with a key in these slots, as long as no other reply has made Manta read the map again. Also not covered: if only two primaries are known, one has moved to another cluster and got slots there, and the other one is down, then the moved node stands for half of the known ones, and the connection follows it into the other cluster.
- Redis Cluster: a write for every primary (`FLUSHDB`, `CONFIG SET`, `ACL SETUSER` and so on) must not miss one and still report success. `Views::agree` refuses it before anything is sent if a primary of the newest view does not answer, if the nodes disagree about who the primaries are, if one of them does not reach a primary, or if keys are moving to a node without slots. Not covered: a takeover in the moment between this check and the write, and `CLUSTER FAILOVER TAKEOVER` while every old primary is cut off from its replicas, because replicas are not asked.
- Redis Cluster: `classifier::redis::first_key` finds the first key of a typed command. When you add a command whose first key is not its first argument, add it there. `redis_complete.rs` compares it with the syntax of every command, and `live_the_server_finds_the_same_first_key` with `COMMAND GETKEYS`. Only the first key decides about the node. Nothing is split: the server refuses keys of different slots with `CROSSSLOT`, and `plain()` explains it. A command that the classifier does not know is refused, because Manta cannot tell its node.
- Redis Cluster: a typed command without a key never goes to a random node without a word (`Cluster::route`). `PING`, `ECHO`, `LOLWUT`, `COMMAND`, `PUBLISH`, `ACL CAT` and `ACL WHOAMI` go to one node, because every node gives the same answer or passes the message on. `DBSIZE` is added up, `KEYS` is joined, and `TIME` is the latest time of all primaries. `SCAN`, `CLIENT KILL`, `CLUSTER` (except `KEYSLOT`), `MODULE`, `SHUTDOWN`, `FAILOVER`, `REPLICAOF`, `SLAVEOF`, `SWAPDB`, and `EVAL`, `EVALSHA` and `FCALL` without a key are refused. All others go to every primary, and the table gets `node` as its **last** column, so that parsers which read columns by position still work. A row limit counts for each node. If some nodes fail, the error names those that ran the command, and a write also says `MAYBE_SAVED`, whatever the reason. Two limits: a primary without slots is not reached, and `CONFIG SET` or `ACL SETUSER` does not reach the replicas, so one that takes over lacks the change.
- Redis Cluster: `MOVED` means that the command did not run. The map is read again, once for all commands that found the same old one, and the command is sent once more, also a write. The second `MOVED` is an error. After `ASK`, a read goes to the new node after `ASKING`, and a write returns "try again". A write whose answer was lost is never sent again, also if the map has changed meanwhile. A write that could not be sent goes to the new owner of the slot, if there is one. The same holds after `CLUSTERDOWN`, which a node that is cut off answers: the command did not run, so the nodes are asked for the map, and the command goes to another owner once, or the error stays.
- Redis Cluster: `Cluster::pipeline` sends one pipeline to each node and puts the replies back in order. A command without a key follows the one before it, so the `TIME` after a `DUMP` comes from the same node. A node whose answer is lost gives an error reply for its own commands only. So a caller of `write_pipe` must look for `MAYBE_SAVED` in the replies too, as `delete_keys` and the restore do.
- Redis Cluster: `apply_mutations` is one transaction, so rows whose keys are in different slots are refused before anything is sent. `kv_apply` dials the node of the key and starts again once after `MOVED`, which can only come before `EXEC` ran.
- Redis Cluster: `kv_scan` reads the primaries one after the other. `ClusterCursor` holds the ID of the node, its cursor, the IDs of the nodes that are left, and a hash of the slots of each. After each page the scanned node is asked for its slots again, because it knows of a move before the others do. A move between other nodes does not matter: the source notices it when its turn comes. If the slots differ, or another process answers for the node, the page says `restart: true` and the caller must drop what it knows about the position. The very first round starts again by itself. While slots move, `CLUSTER NODES` of a node tells where its keys go: such a node must be scanned before the target, otherwise a key could move to a node that is done. If slots move in both directions between two nodes, or to a node that has no slots yet, the scan is an error. A node that is down comes last, so that the keys of the others are found before the error. A page ends before a node that does not answer, and the next one returns the error, or starts again if a replica has taken over. With the Redis default `cluster-require-full-coverage yes`, the other nodes refuse commands with keys as soon as slots are not served (`CLUSTERDOWN`), so then nothing can be listed or read.
- Redis Cluster: `kv_primary` is a counter, not an address. It goes up when a node serves slots of another one and was a replica in the last look, or was not there (`replica_took_over`). Such a node may lack the last writes. Slots that move between primaries lose nothing and do not change it, so a restore goes on. If only nodes answer that are behind the map in use, it is an error. A takeover and one back between two looks are not noticed.
- Redis Cluster: an old primary can confirm a write around the takeover that is then lost. Measured on Redis 8.12 with a node timeout of 15 s, one run each: a primary that was frozen until its replica had taken over confirmed one write (of 827) when it woke up, and that write was gone. `CLUSTER FAILOVER` lost none of 885, and a killed primary none of 828. Manta does not ask before each write, as it does with Sentinel. A network split was not measured.
- Redis Cluster: `kv_names_everywhere` gives a name for each primary that begins like a given one, in a slot of that primary. The restore sends its question before "Delete all keys" under each of them, because versions and rights can differ from node to node. Without a cluster, it is the name itself.
- Redis: `kv_capabilities` caches its answer for one server process: after an upgrade or a failover it asks again. Only `NOPERM` and unknown commands count as "feature absent". Errors that can pass, such as `BUSY` and `LOADING`, are returned and not cached.
- Redis: every save goes through `check` and `commit` in `apply.rs`: `WATCH` and all reads in one pipeline, `MULTI` alone, the commands, `EXEC` alone. Never use `Pipeline::atomic()`: it sends everything in one piece, and if the user may not run `MULTI`, the server still runs the other commands one by one. Only a lost reply to `EXEC` means "result is unknown". Before that, nothing was saved.
- Redis: an error inside the `EXEC` reply means that the other commands did run. So `validate` and `check` must find every value that the server refuses only while it runs a command: scores, stream IDs, JSON text, TTLs, a rename of a key that lost its last item.
- Redis: `WATCH` covers the whole key. Another client that changes any field, the TTL or the new name between the check and `EXEC` causes a `Conflict`. A change to another field before the check does not.
- Redis: `SET`, `JSON.SET` on Valkey, and the delete of the last item of a collection drop the TTL, so `check` sends it again, before `RENAMENX`. Do not send it in other cases: it would make the key live longer. `HSET` drops the TTL of the field, which `HPEXPIRE` restores, or `HEXPIRE` if the server knows only `HTTL` (Dragonfly). Then the field can end up to a second earlier or later than before.
- Redis: `apply_mutations` saves strings, TTLs, new keys and deletes. It refuses to replace the value of a collection and names the command for single items. Rows that change nothing are not counted.
- Redis: `RESTORE … REPLACE` with a past expiry deletes the key that is there, so `kv_restore` skips such entries. `kv_dump` fails if one key cannot be read, because a dump must not look complete when it is not. It needs the right to run `TYPE`, `DUMP`, `PTTL` and `TIME`: without one of them, a backup stops at the first key.
- Redis: `to_query_result` replaces the passwords in `CONFIG GET` and the hashes in `ACL LIST` / `ACL GETUSER` with `<redacted>`. Every reply to a user or agent command must go through it.
- Redis: `kv_scan` and `kv_read` stop after about 1 s and return a cursor. A page may be empty and still have a `next_cursor`. Two pages may hold the same key, field or member: only one page is free of duplicates.
- Redis: `fetch_page` loads at most `COLLECTION_ITEM_CAP` (200) items per collection. A shorter one must be complete. `HSCAN` and `SSCAN` can return a few items of a small collection and a cursor for the rest, so `load_rows` follows the cursor and has no time limit.
- Redis: an expired key looks like an empty collection, so an `HSCAN` or `LRANGE` that follows the expiry looks like the end of the value. Every part is therefore sent with a `PTTL` after it. If the key is gone, `kv_read` returns "no longer exists", and `fetch_page` and `stream_read` leave the row out.
- Redis: `kv_scan` and `fetch_page` list a key that the ACL user may not read with the type `unknown`. In `fetch_page`, a forbidden value or one whose type just changed is a `<NOPERM …>` or `<WRONGTYPE …>` cell. In `stream_read` all of these are errors.
- Redis: the prefixes from `get_schema` are glob patterns. Special characters in the key names are escaped (`t4\[ab\]:*`), so pass a listed name on unchanged.
- Redis: `kv_read` opens JSON documents up to 10 MiB of text, checked after the read. `MEMORY USAGE` says little about the length of the text, so it only refuses documents above 100 MiB of memory before they are loaded.
- Redis: `stream_read` sends rows in scan order and ignores `sort`. A key can come twice when the server shrinks its key table during the scan.
- Valkey, KeyDB and Dragonfly use `RedisDriver` as it is. Never ask which engine it is: a Redis connection can lead to any of these servers. Decide by the reply, or by `kv_capabilities`. Tested with Valkey 8.1.13, KeyDB 6.3.4 and Dragonfly 2.2.1:
  - Valkey: `HPTTL`, RedisJSON and the option for certificate names are missing. Standalone, Sentinel and Cluster pass the live tests.
  - KeyDB: answers `unknown` to `TYPE` for its nested hashes and cron jobs. `MEMORY USAGE` of either and `DUMP` of a nested hash crash the server, so neither is sent for this type (`UNKNOWN_TYPE`). Cluster is not offered: in three runs of the live tests, writes hung for a minute after a takeover, a takeover did not happen within 30 s, and a rename across slots was once accepted. Sentinel passes.
  - KeyDB: `UNLINK` answers 0 and keeps the key while another client runs `SCAN` or `KEYS`. So `delete_command` sends `DEL`, unless `COMMAND INFO` answered and does not know `KEYDB.CRON` (`KvCapabilities::unlink`). The run history names the command that was sent (`KvCapabilities::delete_command`). `DEL` is no full solution: with `lazyfree-lazy-user-del yes` it does the same. The reply tells the truth on every server, so a delete that is answered with 0 is checked with `TYPE` (`still_there`): if the key is still there, or if that cannot be checked, the delete is an error. It is not sent again.
  - KeyDB: a `KEYDB.NHSET` with several values and no dot in the name makes a key that says it is a list, but `LLEN`, `LRANGE` and `DUMP` crash the server. Nothing tells it from a real list, so Manta cannot avoid this.
  - Dragonfly: has no `OBJECT`, so the encoding is not shown, and field TTLs only in seconds. It refuses a score with a plus sign, but only while it runs the transaction, so `KvKeyChange::commands` takes the sign off. A refusal by ACL does not name the command. `WATCH`, `MULTI` and `EXEC` protect a save as on Redis. Cluster and Sentinel are not offered, because they were not tested.
- MongoDB: the driver default database is `admin`, but `EngineKind::implicit_default_database` returns `test`.
- `build_edit_sql_in` rejects an empty `primary_key` with `QueryRejected`, because the statement would otherwise update every row. Keep that check.
- `PageRequest.filter` is raw SQL and cannot be bound. Run page queries only on read-only paths.
- New serde fields on `ColumnInfo`, `IndexInfo`, `PageRequest`, `QueryResult`, `CellEdit` and similar types must use `#[serde(default, skip_serializing_if = ...)]`. The tests assert backward-compatible JSON.
- `ResolvedSecrets` and `MantaError` debug output must stay redacted.
- The `mysql` driver reports `cfg.engine`, so the same struct serves MySQL, MariaDB, Doris, and StarRocks; the `postgres` driver likewise reports `cfg.engine` across PostgreSQL, Redshift, and QuestDB.

## Redis performance
Measured on 2026-12-28 with a release build on an i9-11980HK, against Redis 8.12.2 in Docker on the same machine: a database with 1,002,209 small keys, and a hash with 1,000,000 fields. "+50 ms" is the same server behind a TCP proxy that adds 25 ms in each direction. Each cell is the median and the worst.

In the app, from the handling of the click until the window has built the frame that shows the result:

| Action | Target | Local | +50 ms |
|---|---|---|---|
| First 500 keys for `*` (20 runs) | under 300 ms | 18 / 22 ms as a list, 14 / 21 ms as a tree | 121 / 125 ms as a tree |
| First page of the big hash, 200 fields (20 runs) | under 200 ms | 18 / 24 ms | 169 / 175 ms |
| A pattern that matches nothing: time between two progress reports | at most 1 s | the whole scan takes 294 / 314 ms (20 runs) | 928 / 935 ms (40 reports in 5 scans) |
| Stop during that scan (12 runs) | at once | not measured, the scan is too short | 10 / 16 ms, and no page came after it |
| Scrolling 100,000 loaded keys, wheel and scrollbar | no visible stutter | 4.3 / 6.6 ms for each frame as a list (370 frames), 4.1 / 6.1 ms as a tree (369 frames) | same, nothing is sent |

- The frames were drawn in software on a virtual screen. The times are the work of the app for a frame (build, layout, paint) without the graphics card, so nobody has looked at the scrolling on a real screen. At 60 Hz a frame has 16.7 ms.
- `TIME_BUDGET` ends a page after 850 ms, but only between two round trips. The last round trip comes on top, so a connection with more than about 100 ms of delay reports less often than each second (calculated, not measured). With a budget of 1 s, the time between two reports was 1,092 / 1,105 ms.
- The rows for the big hash and for scrolling were measured before the budget changed from 1 s to 850 ms. Neither uses it up.
- Each "Load more" of 5,000 keys updates the list on the UI thread. That took 16 / 30 ms while the list grew to 100,000 keys.

In the driver only:

| Call | Local | +50 ms |
|---|---|---|
| `kv_scan`, first 500 keys, new connection (20 runs) | 1.6 / 2.8 ms | 107 / 107 ms |
| `kv_read`, first page of the big hash, new connection (20 runs) | 1.1 / 2.0 ms | 209 / 210 ms |
| the same, second read (20 runs) | 0.7 / 0.8 ms | 157 / 158 ms |
| `kv_scan`, a pattern that matches nothing, each page | 229 / 246 ms (5 pages in 5 scans) | 912 / 923 ms (40 pages in 5 scans) |

- The metadata of a batch takes one round trip (target: 1). `scan_uses_one_pipeline_for_metadata` checks it with a mock.
- The first read on a new connection also asks for `kv_capabilities`. That is one more round trip, which the key tab has done before the user opens a key.

## Tests
- Unit tests live inline (`#[cfg(test)]`) in each driver, plus in `manta-core` `driver.rs` and `connection.rs`.
- Integration tests are in `crates/manta-drivers/tests/`:
  - SQLite (no external services): `sqlite_cancel`, `sqlite_fk`, `sqlite_import`, `sqlite_mutations`, `sqlite_routines`, `sqlite_script`, `sqlite_stream`, `sqlite_store_manager`.
  - `duckdb`: in-process.
  - `ssh_tls`: in-process SSH server and TLS on loopback; keys are generated at runtime.
  - `connection_groups`: store group persistence.
  - `pg_mysql`: unit tests always run. Live tests are `#[ignore]` and need `MANTA_TEST_PG_URL` / `MANTA_TEST_MYSQL_URL`. `MANTA_TEST_MYSQL_ENGINE=mariadb` switches the MySQL tests to MariaDB.
  - `clickhouse_live`: live smoke test is `#[ignore]` and reads `MANTA_TEST_CLICKHOUSE_PORT` (optional `MANTA_TEST_CLICKHOUSE_USER`, default `"default"`, and `MANTA_TEST_CLICKHOUSE_PASSWORD`).
  - `wave1_olap`: unit tests always run. Live tests are `#[ignore]` and read `MANTA_TEST_REDSHIFT_URL`, `MANTA_TEST_DORIS_PORT` (optional `MANTA_TEST_DORIS_PASSWORD`), `MANTA_TEST_STARROCKS_PORT` (optional `MANTA_TEST_STARROCKS_PASSWORD`), and `MANTA_TEST_QUESTDB_PORT` (optional `MANTA_TEST_QUESTDB_USER` / `MANTA_TEST_QUESTDB_PASSWORD`).
  - `wave2_http_olap`: unit tests always run. Live tests are `#[ignore]` and read `MANTA_TEST_TRINO_PORT` (optional `MANTA_TEST_TRINO_USER` / `MANTA_TEST_TRINO_PASSWORD`), `MANTA_TEST_PRESTO_PORT` (optional `MANTA_TEST_PRESTO_USER` / `MANTA_TEST_PRESTO_PASSWORD`), `MANTA_TEST_DRUID_PORT` (optional `MANTA_TEST_DRUID_USER` / `MANTA_TEST_DRUID_PASSWORD`), and `MANTA_TEST_PINOT_PORT` (optional `MANTA_TEST_PINOT_CONTROLLER_URL` / `MANTA_TEST_PINOT_TOKEN`).
  - `wave3_cloud_live`: unit tests always run. Live smoke tests are `#[ignore]` and read `MANTA_TEST_SNOWFLAKE_ACCOUNT` / `MANTA_TEST_SNOWFLAKE_TOKEN`, `MANTA_TEST_BIGQUERY_PROJECT_ID` (optional `MANTA_TEST_BIGQUERY_SA_JSON` / `MANTA_TEST_BIGQUERY_SA_PATH` / `MANTA_TEST_BIGQUERY_LOCATION`), `MANTA_TEST_DATABRICKS_HOST` / `MANTA_TEST_DATABRICKS_HTTP_PATH` / `MANTA_TEST_DATABRICKS_TOKEN`, and `MANTA_TEST_ATHENA_REGION` / `MANTA_TEST_ATHENA_S3_OUTPUT` (optional `MANTA_TEST_ATHENA_WORKGROUP` / `MANTA_TEST_ATHENA_CATALOG` / `MANTA_TEST_ATHENA_PROFILE`).
  - `mongodb_live`: URL/config helper unit tests always run. The live Docker integration test (`live_mongodb_full_suite`) is `#[ignore]` and reads `MANTA_TEST_MONGO_URL`, exercising connect, collection create/rename/drop, index create/list/drop, `fetch_page` (`canonical_extjson` + `projection` + `sort`), `$set`/`$unset` patch mutations under projection, `replace_one`, `stream_read`, `import_rows`, `.explain("executionStats")`, `adminCommand` (`serverStatus`, `currentOp`), `dbStats`, `validate`, and read-only safety rejections.
- Commands:
  - `cargo test -p manta-app --test engine_registry_contract` (enforces `EngineKind::ALL` exhaustiveness, `EngineSpec.features` parity with all 6 domain dialect resolvers, and `ReleaseStatus::ReleaseComplete` zero-`Todo` gate)
  - `cargo test -p manta-drivers`
  - `cargo test -p manta-core`
  - Live: start the containers (no compose file is checked in):
    ```
    docker run -d --name manta-test-pg -p 127.0.0.1:15432:5432 \
      -e POSTGRES_USER=manta -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=bughunt postgres:16
    docker run -d --name manta-test-mysql -p 127.0.0.1:13306:3306 \
      -e MYSQL_ALLOW_EMPTY_PASSWORD=yes -e MYSQL_DATABASE=bughunt mysql:8.4
    docker run -d --name manta-test-mariadb -p 127.0.0.1:13307:3306 \
      -e MARIADB_ALLOW_EMPTY_ROOT_PASSWORD=1 -e MARIADB_DATABASE=bughunt mariadb:11
    ```
    Containers created with another database name need `CREATE DATABASE bughunt` first. Then:
    ```
    MANTA_TEST_PG_URL=postgres://manta@127.0.0.1:15432/bughunt \
    MANTA_TEST_MYSQL_URL=mysql://root@127.0.0.1:13306/bughunt \
    cargo test -p manta-drivers --test pg_mysql -- --ignored
    ```
  - MariaDB: port 13307 with `MANTA_TEST_MYSQL_ENGINE=mariadb`.
  - ClickHouse Docker container:
    ```
    docker run -d --name manta-test-clickhouse -p 127.0.0.1:18123:8123 \
      -e CLICKHOUSE_USER=default -e CLICKHOUSE_PASSWORD=manta \
      -e CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1 clickhouse/clickhouse-server:latest
    MANTA_TEST_CLICKHOUSE_PORT=18123 MANTA_TEST_CLICKHOUSE_PASSWORD=manta \
    cargo test -p manta-drivers --test clickhouse_live -- --ignored
    ```
  - Wave 1 OLAP Docker containers (Doris, StarRocks, QuestDB):
    ```
    docker run -d --name manta-test-doris -p 127.0.0.1:19030:9030 -p 127.0.0.1:18030:8030 -p 127.0.0.1:18040:8040 \
      apache/doris:all-in-one-4.1.3
    docker run -d --name manta-test-starrocks -p 127.0.0.1:29030:9030 -p 127.0.0.1:28030:8030 -p 127.0.0.1:28040:8040 \
      starrocks/allin1-ubuntu
    docker run -d --name manta-test-questdb -p 127.0.0.1:18812:8812 -p 127.0.0.1:19000:9000 \
      questdb/questdb
    ```
    Wait ~30 s for FE/BE startup on Doris and StarRocks, then run:
    ```
    MANTA_TEST_DORIS_PORT=19030 \
    MANTA_TEST_STARROCKS_PORT=29030 \
    MANTA_TEST_QUESTDB_PORT=18812 \
    cargo test -p manta-drivers --test wave1_olap -- --ignored
    ```
    For Amazon Redshift (no local container), run `live_redshift_smoke` with:
    ```
    MANTA_TEST_REDSHIFT_URL=redshift://user:pass@host:5439/dev \
    cargo test -p manta-drivers --test wave1_olap live_redshift_smoke -- --ignored
    ```
  - Wave 2 HTTP OLAP Docker containers (Trino, Presto, Druid, Pinot):
    ```
    docker run -d --name manta-test-trino -p 127.0.0.1:18080:8080 trinodb/trino
    docker run -d --name manta-test-presto -p 127.0.0.1:18081:8080 prestodb/presto
    docker run -d --name manta-test-pinot -p 127.0.0.1:18099:8000 -p 127.0.0.1:19001:9000 \
      apachepinot/pinot:latest QuickStart -type batch
    ```
    Note: Pinot `QuickStart` binds the broker HTTP listener to port `8000` (standalone Pinot brokers default to `8099`). Pinot brokers also reject `SHOW TABLES` (`[code 150] SQLParsingError: Unsupported SQL type - DDL`), so `ping()` uses `SELECT 1` and broker-only `get_schema(db, None)` returns an empty object list when no controller URL is configured.
    Apache Druid runs as a multi-service stack (coordinator, broker, router on port `8888`, historical, middlemanager, zookeeper, metadata DB) rather than a bare `docker run apache/druid`; start it with the official Druid Docker Compose quickstart (`druid-31.0.0` verified with router mapped to `127.0.0.1:18888:8888` and `DRUID_XMX=512m` / `DRUID_MAXDIRECTMEMORYSIZE=512m` to fit an 8 GiB Docker VM).
    Wait for the coordinators/brokers/routers to become ready, then run:
    ```
    MANTA_TEST_TRINO_PORT=18080 \
    MANTA_TEST_PRESTO_PORT=18081 \
    MANTA_TEST_DRUID_PORT=18888 \
    MANTA_TEST_PINOT_PORT=18099 \
    MANTA_TEST_PINOT_CONTROLLER_URL=http://127.0.0.1:19001 \
    cargo test -p manta-drivers --test wave2_http_olap -- --ignored
    ```
  - MongoDB Docker container:
    ```
    docker run -d --name manta-test-mongo -p 127.0.0.1:27017:27017 mongo:7
    MANTA_TEST_MONGO_URL=mongodb://127.0.0.1:27017 \
    cargo test -p manta-drivers --test mongodb_live -- --ignored
    ```
  - The same PG/MySQL env vars run the `manta-app` live tests (`data_rewind`, `server_dashboard`): `cargo test -p manta-app -- --ignored live_`.
- No live test targets MSSQL; its coverage is the inline unit tests. `tests/redis_live.rs` (`MANTA_TEST_REDIS_URL`) covers Redis saves, conflicts, dump and restore, reply tables, key scans and paged reads of every type. `MANTA_TEST_REDIS_ENGINE=Valkey` (or `KeyDB`, `Dragonfly`) runs it for another engine. CI runs it on Linux against `redis:8` only. `live_a_delete_during_scans_is_saved_or_an_error` is skipped unless `MANTA_TEST_REDIS_ALONE` is set: run it alone, because its scans disturb the other tests on KeyDB. `live_sentinel_failover` is skipped unless `MANTA_TEST_REDIS_SENTINEL` is set, and the `live_cluster_*` tests unless `MANTA_TEST_REDIS_CLUSTER` is set: `tests/docker/redis-compose.yml` starts the servers and says how to run them. A test that needs another client to act in the middle of a save uses `connect_with_rival`.

## Common changes
- **Add a trait method:** add it to `DriverAdapter` with a default body that returns `Unsupported` or empty, so the other drivers still compile. Override it per engine. Add a `Mock` test in `driver.rs` for the default.
- **Change value mapping:** edit `from_sql` / `from_text` / `from_my` / `column_data_to_value` / `json_to_value` / `from_duck`. Edit the reverse direction too (`to_sql`, `PgText`, `to_my`, `to_duck`, the literal renderers).
- **New SQL builder:** put it in `sql_util.rs`. Drive quoting, placeholders, pagination, and bind limits from `engine.spec().sql` (`SqlSyntaxSpec`) via `quote_ident` / `param_style`, and return a matching `*_bind_values` helper.
- **Make an engine cancellable:** see the `cancel.rs` contract, then set `supports_cancel: true`.

### Adding a new engine (100% release-complete 5-step checklist)
1. **Core spec (`manta-core`)**:
   - `crates/manta-core/src/connection.rs`: add the variant to `EngineKind` and `EngineKind::ALL`, and wire it in `EngineKind::spec`.
   - `crates/manta-core/src/engine_spec.rs`: define its `const EngineSpec` with `release_status: ReleaseStatus::ReleaseComplete`, identity/picker metadata, namespace settings (`uses_schema_namespace`, `default_schema`), `url_schemes`, `filter_syntax`, `sql: Option<SqlSyntaxSpec>`, and `EngineFeatures`.
2. **Agent skill & classifier security (`manta-core`)**:
   - `crates/manta-core/src/skill.rs`: add the compiler-enforced `EngineKind` arm in `render_skill`.
   - `crates/manta-core/src/classifier/mod.rs`: reuse an existing `SqlParserDialectKind` in `SqlSyntaxSpec` to inherit its dangerous-function blocklist (adding engine-specific functions to `SqlSyntaxSpec::extra_dangerous_functions`), or add a new `SqlParserDialectKind` variant and review/implement its `dialect_for_kind` and `function_effect` arms.
3. **Brand UI (`manta-app`)**:
   - `crates/manta-app/src/ui/brand.rs`: add compiler-enforced `engine_icon` and `brand_fallback` arms (plus SVG asset under `assets/brand/` if applicable).
   - `form::PROFILES`, `connection_url`, `sql_util`, `table_ops`, and capability-gated GPUI views automatically derive from `EngineKind::ALL` and `engine.spec()`. (Optional: update `UrlError::Unsupported` text in `crates/manta-app/src/connection_url.rs`, `connection_import::map_supported_engine`, `cloud_auth::map_rds_engine`, `connection_dialog::tabs_for_engine`, or `store::applicable_secrets` / `ConnectionManager::test` if file-based.)
4. **Driver implementation (`manta-drivers`)**:
   - `crates/manta-drivers/Cargo.toml`: add a feature with optional deps (and add to `default` if appropriate).
   - `crates/manta-drivers/src/<engine>.rs`: implement `DriverAdapter` with `connect(cfg, secrets, ssh: Arc<SshTunnelManager>)`, `ssh.open_for_connection`, `tls::build_rustls_config`, connect timeout (15 s convention), liveness check, honest `DriverCapabilities`, read-only `execute_read`, and `close`.
   - `crates/manta-drivers/src/lib.rs`: add `#[cfg(feature)] pub mod` and `reg.register(...)` in `register_builtin_drivers` (or share an existing driver).
   - Note: `profiles::resolve_effective_connection` reads `cfg.engine.spec().default_port` for AWS IAM token signing (falling back to 5432 if `None`).
5. **All 6 domain dialects + contract verification (`manta-app`)**:
   - Register the engine in all 6 exhaustive resolvers — `explain::explain_dialect`, `server_dashboard::dashboard_dialect`, `backup::backup_dialect`, `backup::interactive_cli_dialect`, `ddl::ddl_dialect`, and `transfer::type_mapper` — reusing an existing family dialect where compatible or adding a new implementation, with **zero `DialectSupport::Todo` entries** (`NotApplicable` only where genuinely impossible for the engine's data model/architecture).
   - Update the exhaustive `match engine` arms in `crates/manta-app/tests/engine_registry_contract.rs` and run `cargo test -p manta-app --test engine_registry_contract` and `cargo test --workspace`. Add unit tests for value mapping/SQL and (optionally) a `docker run` line in the Tests section above + an `#[ignore]` live test.
