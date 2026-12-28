# Backup & Restore

Backs up and restores a whole database, or selected tables, for PostgreSQL, MySQL, MariaDB, SQLite, DuckDB, MongoDB, Redis, Valkey, KeyDB and Dragonfly. Each engine is a `BackupDialect` resolved by `backup::backup_dialect` (`crates/manta-app/src/backup/dialect.rs`); the interactive CLI is a separate `InteractiveCliDialect`, which more engines support. PG and MySQL/MariaDB shell out to external CLIs (`pg_dump`, `pg_restore`, `psql`, `mysqldump`/`mariadb-dump`, `mysql`/`mariadb`). Those runs reuse the connection's saved SSH tunnel, TLS settings and keyring secrets, and pass credentials through env vars or private temp files, never argv. SQLite uses a native pure-Rust path (`rusqlite` + `flate2`) and needs no CLI. DuckDB copies its single database file, also with no CLI. MongoDB uses `mongodump` / `mongorestore` archives. The key-value engines have a built-in format with every key of one database, also with no CLI. The engine is GPUI-free (`manta_app::backup`). The UI is `BackupRestoreDialog` (bin crate).

## Key files
- `crates/manta-app/src/backup/mod.rs` — formats, options, progress/log tail, `BackupError`, filename helpers, restore file probing, `redact_secrets`.
- `crates/manta-app/src/backup/run.rs` — async orchestrators `run_backup` / `run_restore`, tunnel opening, child-process runners.
- `crates/manta-app/src/backup/tools.rs` — CLI discovery (`detect_tool`), `CommandSpec` builders for dump/restore/interactive CLI.
- `crates/manta-app/src/backup/temp_secrets.rs` — `TempSecretDir`, an RAII private dir for `my.cnf` and client key PEMs.
- `crates/manta-app/src/backup/sqlite.rs` — native SQLite backup (`VACUUM INTO`, SQL dump) and staging-safe restore.
- `crates/manta-app/src/keyvalue/backup.rs` — key-value backup file, its check, backup and restore.
- `crates/manta-app/src/views/backup_restore_dialog.rs` — `BackupRestoreDialog` (Backup and Restore tabs).
- `crates/manta-app/src/panes/mod.rs` — opens the dialog and handles `BackupRestoreEvent`. It also uses `tools::build_interactive_cli_command` + `TempSecretDir` to launch an interactive DB CLI in the terminal.

## Core types & functions
- `BackupFormat` — `SqlPlain` (.sql), `SqlGzip` (.sql.gz), `PgCustom` (.dump, PG only), `SqliteFile` (.db, SQLite only), `DuckDbFile` (.duckdb), `MongoArchive` (.archive), `MongoArchiveGzip` (.archive.gz, the MongoDB default) and `KeyValueDump` (.mkv.gz, Redis). Has `formats_for(engine)`, `default_for(engine)` (from the dialect), `label`, `extension`.
- `RestoreFormat` — `SqlPlain`, `SqlGzip`, `PgArchive`, `SqliteFile`, `DuckDbFile`, `MongoArchive`, `MongoArchiveGzip`, `KeyValueDump`. Detected by `probe_restore_file(path, engine)` from magic bytes and extension. Rejects empty files and engine mismatches.
- `BackupOptions` — `format`, `include_schema`, `include_data`, `add_drop`, `single_transaction`, `include_routines`, `tables` (empty = all), `custom_tool_path`.
- `RestoreOptions` — `clean_before_restore`, `stop_on_error` (default true), `replace_existing` (key-value only, default false: keys that exist are skipped), `custom_tool_path`.
- `BackupProgress` — `bytes_processed: Arc<AtomicU64>`, `keys_processed` / `keys_total` (key-value only) plus a bounded log deque (`MAX_LOG_LINES` = 100). Methods: `push_log(line, redact)`, `snapshot_logs`, `tail_text`.
- `redact_secrets(text, secrets)` — replaces secrets of length ≥ 6 with `<redacted>`.
- `BackupSummary`, `RestoreSummary` (`pre_restore_backup: Option<PathBuf>`, SQLite only). Both have `keys` for key-value databases.
- `BackupError` — `ReadOnlyConnection`, `ToolNotFound`, `InvalidOptions`, `UnsupportedFormat`, `SqlCipherUnsupported`, `InMemoryUnsupported`, `Cancelled`, `Incomplete { cancelled, message }` (a key-value restore that ended early or that some keys failed in, with the counts), `ProcessFailed { exit_code, stderr_tail }`, `Io`, `SshOrAuth`.
- `default_backup_filename(db, format)` — `<sanitized>_<YYYYmmdd_HHMMSS>.<ext>`. `rewrite_extension(path, format)` swaps the extension when the format changes.
- `run::BackupContext` — `worktree`, `store: ConnectionStore`, `manager`, `ssh: SshTunnelManager`, `data_dir`, `progress`, `cancel`, `connection` (as the user saw it in the dialog).
- `run::run_backup(ctx, output_path, opts)`, `run::run_restore(ctx, input_path, opts)`.
- `tools::ToolKind` — `PgDump`, `PgRestore`, `Psql`, `MysqlDump`, `MysqlClient`, `Sqlite3`, `DuckDbCli`, `ClickHouseClient`, `TrinoCli`, `PrestoCli`, `SnowCli`, `BigQueryCli`, `DatabricksCli`, `MongoDump`, `MongoRestore`, `Mongosh`, `RedisCli`, `ValkeyCli`, `KeyDbCli`. Methods: `display_name`, `install_hint`.
- `tools::detect_tool(engine, kind, custom_override) -> Option<ToolInfo>` — checks the custom path, else candidate bin dirs (PATH + OS install dirs, versioned dirs newest first). For MariaDB it prefers `mariadb-*` names.
- `tools::CommandSpec { program, args, env_additions, env_removals }`. Its `Debug` impl hides env values. `to_std_command()` applies the env changes.
- `tools::build_pg_dump_command`, `build_pg_restore_command`, `build_mysql_dump_command`, `build_mysql_restore_command`, `build_interactive_cli_command`, `interactive_cli_tool(engine)`, `interactive_cli_refuses_read_only(engine)`, `interactive_cli_launch_refusal(built, now)`.
- `tools::escape_mysql_option_value`, `format_pg_table_pattern`.
- `temp_secrets::TempSecretDir::{new(base_dir), write_secret_file(name, bytes), path}`.
- `keyvalue::backup::{run_kv_backup, run_kv_restore, verify_file, check_file, file_notice}`, `BackupHeader`.
- `sqlite::backup_sqlite`, `sqlite::restore_sqlite`, `sqlite::split_sqlite_statements`.
- `views::backup_restore_dialog::BackupRestoreDialog`, `BackupRestoreTab`, `BackupRestoreEvent` (`BackupFinished`, `RestoreFinished { worktree, connection }`, `Closed`), `BackupDialogServices`.

## How it works
Backup (`run_backup`):
1. Reject the run if neither schema nor data is selected (unless the format is `SqliteFile`).
2. `load_config_and_secrets` reads the `ConnectionConfig` and `ResolvedSecrets` from the `ConnectionStore` inside `spawn_blocking`.
3. SQLite: `backup_sqlite` in `spawn_blocking`.
   - `SqliteFile`: opens the DB read-only and runs `VACUUM INTO` a sibling temp path, then renames it to the output. This is WAL-safe.
   - SQL formats: a full dump that keeps `sqlite_sequence`, generated columns, triggers, views, BLOBs, NaN/Inf and NUL-containing strings.
4. PG/MySQL:
   - `open_backup_tunnel` uses SSH or a custom tunnel command if configured.
   - In `spawn_blocking`, `detect_tool` runs, a `TempSecretDir` is created under `data_dir`, and the right `build_*_command` builds the `CommandSpec`.
   - `execute_backup_process` writes the child's stdout (gzip-encoded if `SqlGzip`) to `.<name>.backup-<uuid>.tmp` beside the output. Stderr goes to `BackupProgress` with secrets redacted.
   - A 50 ms poll loop kills the child on cancel. On success the temp file is fsynced and renamed to the output. On any failure the temp file is removed.
   - Disk-write errors are checked before the exit status, so a full disk (ENOSPC) is reported instead of the child's SIGPIPE.

Restore (`run_restore`):
1. Reject `AccessMode::ReadOnly` connections. `staged::refusal` compares the saved connection with the one in the dialog, and refuses the restore if it is Prod now, has other settings or is gone. Run `probe_restore_file`.
2. SQLite:
   - Hold `manager.begin_maintenance(conn_id)` for the whole restore (this blocks the pooled connection).
   - `restore_sqlite` first writes `<db>.pre-restore-<stamp>[-n].bak` (WAL checkpoint + `VACUUM INTO`).
   - `.db` input: copied into a staging file, then atomically renamed over the DB.
   - `.sql`/`.sql.gz` input: applied to a staging DB. The staging DB is seeded from the current DB unless `clean_before_restore`. Statements come from `split_sqlite_statements`, and `stop_on_error` is honored. The staging DB is then renamed over the target and WAL sidecars are removed.
3. PG:
   - `PgArchive` uses `pg_restore` (`--no-owner --no-privileges`, optional `--clean --if-exists`, `--exit-on-error` when `stop_on_error`).
   - SQL uses `psql --no-psqlrc` (`-v ON_ERROR_STOP=1` when `stop_on_error`).
4. MySQL/MariaDB: uses the `mysql`/`mariadb` client with `--database=`, plus `--force` when not `stop_on_error`.
5. For SQL formats, `execute_restore_process` streams the file (gunzipped if needed) into the child's stdin.

Key-value databases (`BackupStrategy::BuiltInKeyValue`, `keyvalue/backup.rs`):
- The file is gzip with one JSON document per line. All keys and values are base64, so binary data survives:
  - `{"manta_kv":1,"engine":"Redis","server_version":"8.2.1","database":"db0"}`
  - `{"k":"<key>","x":<expiry in Unix ms, or null>,"d":"<DUMP payload>"}` for each key
  - `{"keys":<number of keys>}`
- Backup: `kv_scan` finds the keys, and a set of all key names removes the ones that a scan repeats. `kv_dump` reads them in batches. A batch starts with 10 keys. It doubles up to 200 keys after less than 8 MiB, and halves down to 1 key after more than 32 MiB. The file is written beside the target and renamed at the end. A key that is gone when its batch is read is left out. A key that cannot be read ends the backup.
- The backup is not a snapshot: keys that change during it may be saved at different moments. The dialog says so.
- Restore: the whole file is checked first (format number, every line, number of keys, gzip checksum, nothing after the end). Then `kv_restore` gets batches of 200 keys or 32 MiB.
- With `clean_before_restore`, the server is asked before anything is deleted: the smallest value of each type in the file goes to `RESTORE <new name> 1 <payload> ABSTTL`. The server checks the version, the checksum and the data, but stores nothing, because the time 1 ms has passed. (A replica that accepts writes keeps the new key, hidden as expired. The delete removes it, but the key stays there if no delete follows, because a later question is refused or the restore is cancelled.) Before these questions, the time of the server is read, because the restore needs it too: if that fails, or if all keys of the file have expired, the restore stops. Only after all this `FLUSHDB ASYNC` runs. A file that never had keys may empty the database.
- A refusal that is true for every key (wrong `DUMP` version, out of memory, read-only replica, no permission for the command) stops the restore. Other refusals are counted per key, and the restore goes on.
- Every end says how many keys were restored, skipped and failed, and names the first three that failed. A batch whose answer was lost is not sent again, and its result is called unknown.
- A value of more than 512 MiB is saved, but a server with the default `proto-max-bulk-len` does not accept it in a restore. The end of the backup and the file information in the restore dialog name these keys (`TooLarge`).
- The dialog checks the file in the background when it is chosen, and shows where it comes from, how many keys it has and how many of them have expired. A file of another engine, of a newer server or of another database is allowed. The dialog tells the user.

Credential plumbing (in `tools.rs`):
- PG: `PGPASSWORD` env. Under a tunnel, `-h <real_host>` stays (for TLS hostname checks) and `PGHOSTADDR=127.0.0.1` is added. `PGSSLMODE` is `disable`, `require` or `verify-full` (+ `PGSSLROOTCERT`). An mTLS key PEM goes to a `pg-client.key` temp file referenced by `PGSSLKEY`.
- MySQL: the password goes into a temp `my.cnf` passed as `--defaults-extra-file=`, which must be the first argument. SSL flags differ by `MysqlFlavor` (Oracle `--ssl-mode=…` vs MariaDB `--ssl`/`--skip-ssl-verify-server-cert`). An mTLS key goes to a `mysql-client.key` temp file.
- Every spec removes the ambient env vars listed in `AMBIENT_ENV_SCRUB` (`PG*`, `MYSQL_*`, `REDISCLI_AUTH`, ...).

Redis CLI tab (`RedisCli`, `append_redis_connection`): `redis-cli`, or `valkey-cli` if there is none. Valkey looks for `valkey-cli` first and KeyDB for `keydb-cli`, then for `redis-cli`. Dragonfly has no client of its own and uses `redis-cli`. `keydb-cli` 6.3.4 and `valkey-cli` 8.1.13 read `REDISCLI_AUTH` and `--user` as `redis-cli` does. It connects like `RedisDriver`:
- The password goes in `REDISCLI_AUTH`. `--user` is sent only with a password, as in the driver. `-n` is the open database.
- Cluster: `-c`, and it starts at the first node of the settings that answers. With TLS, `redis-cli` compares the certificate of every node with the name of the first one, so a cluster needs one certificate name for all nodes, or the check turned off.
- TLS: `--sni` is the host of the connection, also through a tunnel, but not for an IP address. The client key goes to a `redis-client.key` temp file. With `danger_accept_invalid_certs` it is `--insecure`, without `--cacert`.
- Only `redis-cli` 8.12 and later compares the certificate with the host name (`--tls-expected-peer-name`). Older versions and `valkey-cli` accept any certificate of a trusted CA, so they are refused for a TLS connection that checks certificates (`redis_cli_checks_host_name`). For such a connection, `detect_interactive_cli` takes a `redis-cli` that can check before the engine's own client.
- Two differences from the driver remain. `redis-cli` trusts only the CA file of the connection if there is one; the driver trusts the system roots too. And `redis-cli` accepts a certificate without a subject alternative name if its common name is the host name; the driver refuses it.
- `redis-cli` has no read-only mode. `read_only_refusal` makes `build_cli_command` fail on Read-Only connections, disables the entry in the "+" menu and leaves it out of the command palette.

`Shell::launch_db_cli` calls `interactive_cli_launch_refusal` twice, for every engine. The first call comes before the credential source and the tunnel. The second one, right before the process starts, compares with the saved connection: a CLI does not start if the connection was deleted, its details changed, or it became Read-Only since the user opened the tab.

Dialog (`BackupRestoreDialog`):
- It checks for the required tool (`refresh_tool_detection`, `ToolStatus`) and offers a custom tool path picker.
- Tables load on demand for the "Selected tables" scope. A 150 ms poll loop re-renders progress.
- `start_backup` / `start_restore` run on the tokio `Handle`. On success the dialog emits an event. `RestoreFinished` makes the shell reload objects and refresh open table views for that worktree.
- Prod restores require typing the database name. This is checked in both `can_start_restore` and `start_restore`.
- Dropping the dialog sets `cancel` so no CLI process is left orphaned.

## Persistence & config
- No persisted settings. Output and input paths are chosen per run via GPUI `prompt_for_new_path` / `prompt_for_paths`.
- Temp secrets: `<data_dir>/tmp-backup-<uuid>/` (mode 0700 on Unix; files 0600, `create_new`). Here `data_dir` is `Services::data_dir`, i.e. `dirs::data_dir()/manta`. On Drop, files are zero-overwritten (first 64 KiB), removed, then the dir is removed.
- Temp outputs: `.<name>.backup-<uuid>.tmp`, `.<db>.restore-<uuid>.tmp` beside the destination.
- SQLite safety snapshots: `<db>.pre-restore-<stamp>.bak` beside the DB file. These are never auto-deleted.

## Invariants & gotchas
- Never put secrets in `CommandSpec.args`. Use `env_additions` or `TempSecretDir`. Keep `CommandSpec`'s `Debug` impl redacting.
- `TempSecretDir` must outlive the child process. It is created inside the same `spawn_blocking` closure as the process runner. Likewise the tunnel is moved into the closure (`_tunnel_keepalive`) so aborting the outer future cannot close it mid-dump.
- On Windows, `TempSecretDir` has no 0700/0600 permission hardening (`#[cfg(not(unix))]` branch).
- PG/MySQL restores are applied directly to the live database, with no pre-restore snapshot. With the "Single transaction" switch (`RestoreOptions::single_transaction`, default on, PG only, independent of "Stop on first error"), PG restores run with `--single-transaction` (`pg_restore`; `psql --single-transaction --file=-` reading stdin), so a failure rolls everything back. Costs: one long transaction holds locks on every restored object (many tables can hit `max_locks_per_transaction`), and dumps with statements that cannot run in a transaction (`CREATE DATABASE`, `CREATE INDEX CONCURRENTLY`) fail. With the switch off, and always for MySQL (DDL auto-commits), a failure can leave a partially restored DB. Only SQLite gets the snapshot and staging rename.
- `redact_secrets` skips secrets shorter than 6 characters. `secret_redactions` sorts secrets longest-first.
- SQLCipher-encrypted and `:memory:` SQLite connections are rejected (`SqlCipherUnsupported`, `InMemoryUnsupported`).
- Redis Cluster: one file holds the keys of the whole cluster. It can be restored into a single server, and the other way round. If the slots change during a backup, the scan starts again, and keys that are in the file already are left out. While slots keep moving, it waits between the scans, up to a second. A restore ends when a node does not answer, and says how many keys of the last batch have an unknown result. Before "Delete all keys", every primary is asked whether it can read the file and what time it is. If one refuses or cannot be reached, no key is deleted.
- `DUMP` payloads are only readable by a server with the same or a newer format. Manta does not convert them: a file of Redis 8 does not go into Redis 6.2, 7.2 or Valkey 8. Tried with every type of key on Redis 8.12, Valkey 8.1.13, KeyDB 6.3.4 and Dragonfly 2.2.1: a file of KeyDB goes into all of them, one of Valkey into all but KeyDB, one of Redis only into Redis. A file of Dragonfly is refused elsewhere as soon as it holds a type that only Dragonfly writes (JSON, a hash with field expiry; for KeyDB also small collections and streams). The question before "Delete all keys" finds all of these, because servers accept or refuse a payload by its first byte.
- The header names the server by its own version field (`server_identity`), so a file from a Redis connection to a Valkey server says "Valkey".
- KeyDB: a backup stops at a nested hash (`KEYDB.NHSET`) or a cron job (`KEYDB.CRON`), whose `TYPE` is `unknown`, because `DUMP` of a nested hash crashes KeyDB 6.3.4. Expiry times of single members (`EXPIREMEMBER`) are not in the file, because `DUMP` leaves them out.
- Never send `REPLACE` when only asking the server about a payload: a time that has passed would delete the key.
- Key-value: each value must arrive within 60 s, so a very large key over a slow line makes every backup fail (see drivers.md). No file is written then.
- If another server process answers during a key-value backup (a restart, a failover, or a proxy that leads to another server), the scan starts again. Keys that are in the file already are left out, and keys that a process lacked are looked for again. The file then holds the keys of both processes. If a value was being read when the connection broke, the backup can also end with the error of the connection.
- The first batch of a key-value backup has 10 keys, whatever their size, and each value is one reply. So the memory it needs depends on the largest values.
- A key-value restore writes directly to the live database. After it ends in any way, the shell reads the key tabs and key counts of the database again (`Shell::show_all_changed`), and staged edits stay.
- SQLite restore without `clean_before_restore` seeds staging from the existing DB, so data-only and partial dumps merge rather than replace.
- `rewrite_extension` strips only the known extensions. Users can still type a mismatched name.
- The read-only check for restore is enforced in `run_restore`, not only in the UI.

## Tests
- Unit tests in each `src/backup/*.rs`:
  - `mod.rs`: filename, extension, probe, redaction.
  - `tools.rs`: argv/env construction, SSL flags, env scrub, mTLS mismatch, interactive CLI.
  - `temp_secrets.rs`: permissions and cleanup.
  - `sqlite.rs`: round-trips, WAL, `.bak` snapshots, partial restore, failed restore leaving the DB intact.
  - `run.rs`: read-only rejection, mock PG CLI covering gzip, env, broken pipe, stderr and cancel.
  - `keyvalue/backup.rs`: file format, damaged files, batches, cancel, counts, the question before the delete.
- Run: `cargo test -p manta-app --lib backup::`.

## Common changes
- Add a backup option:
  - Add a field to `BackupOptions` and set it in `default_for`.
  - Map it to flags in `build_pg_dump_command` / `build_mysql_dump_command`, and in `write_sqlite_sql_dump` if relevant.
  - Add a dialog control and extend the `tools.rs` tests.
- Support a new engine:
  - Extend `BackupFormat::formats_for`, the `ToolKind` match in `run_backup`/`run_restore`, and `detect_tool` names.
  - Add a builder and a `probe_restore_file` rule.
- Add a tool install location: edit `candidate_bin_dirs`.
- New secret type: add it to `secret_redactions` and pass it via env or `TempSecretDir`, never argv.
