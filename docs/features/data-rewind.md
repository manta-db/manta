# Data Rewind

Undo history for edits committed from the Data Grid. Just before a grid commit runs, the pre-images of updated cells and of deleted rows are captured. They are encrypted with AES-256-GCM and stored in a local SQLite file for 7 days. From the Data Rewind dialog the user can check those rows against the live database for drift and restore a selection through `apply_mutations`. A restore records its own reverse snapshot, so it can be rewound too. The engine is GPUI-free (`manta_app::rewind`). The UI is `DataRewindDialog` (bin crate).

## Key files
- `crates/manta-app/src/rewind/mod.rs` — payload model, capture, lookup SQL, drift evaluation, restore mutation/preview builders, value helpers.
- `crates/manta-app/src/rewind/store.rs` — `RewindStore`: encrypted SQLite storage with retention pruning.
- `crates/manta-app/src/rewind/crypto.rs` — `RewindKey`: key management plus `seal`/`open`.
- `crates/manta-app/src/views/data_rewind_dialog.rs` — `DataRewindDialog` (left: timeline; right: drift review, SQL preview, Restore).
- `crates/manta-app/src/views/tabular_grid.rs` — the commit path calls `capture_commit_snapshot` and then `RewindStore::record`. It also shows `rewind_count`.
- `crates/manta-app/src/main.rs` — builds the `RewindKey` and the `RewindStore` at startup.
- `crates/manta-app/src/panes/mod.rs` — opens the dialog (`DataRewindDialog::new`). Calls `services.rewind.forget_connection(id)` when a connection is deleted.

## Core types & functions
- `MAX_VALUE_BYTES` (1 MiB per cell), `LOOKUP_BATCH_SIZE` (100 PK predicates per SELECT).
- `RewindPayload { updates: Vec<RowUpdateDelta>, deletes: Vec<DeletedRowSnapshot>, inserted_count, skipped_oversized }` — serde JSON, which is then encrypted.
- `RowUpdateDelta { primary_key, changes: Vec<CellDelta> }`, `CellDelta { column, before, after }`.
- `DeletedRowSnapshot { primary_key, values }` — all non-generated columns of the deleted row.
- `RewindSnapshotMeta` — the unencrypted index columns plus `summary()`.
- `DriftState` — `Clean`, `Drifted { current }`, `AlreadyRestored`, `RowMissing`, `PkConflict`. Methods: `is_clean`, `can_select` (only Clean or Drifted), `badge`.
- `ReviewKind` (`Update` | `Delete`), `RowReview { primary_key, kind, drift, selected }`, `pk_label()`.
- `schema_supports_rewind(schema)` — returns false for views and for tables without a PK column.
- `capture_commit_snapshot(engine, schema, page, staged) -> Option<RewindPayload>`.
- `build_lookup_queries(engine, object, payload) -> Vec<String>` — batched `SELECT ... WHERE (pk=..) OR (...)`.
- `evaluate_drift(engine, payload, current_batches) -> Vec<RowReview>`.
- `build_restore_mutations(reviews) -> Vec<RowMutation>` — an update becomes one `RowMutation::Update(CellEdit)` that sets `before` values (the first column plus `extra_sets`). A delete becomes `RowMutation::Insert(RowInsert)`.
- `build_reverse_payload(reviews) -> Option<RewindPayload>`.
- `build_restore_preview_sql(engine, object, mutations)` — preview SQL with values inlined.
- `values_equivalent`, `value_byte_len`, `format_value_short`, `format_snapshot_time`.
- `store::RewindStore` — `open(db_path, key, now_ms)`, `open_in_memory(key)`, `with_limits`, `record(wk, object, engine, payload, now_ms) -> id`, `list_for_table`, `count_for_table`, `load_payload(id)`, `forget_connection(id)`.
- `store::RETENTION_MS` (7 days), `MAX_SNAPSHOTS_PER_TABLE` (50), `MAX_TOTAL_BYTES` (32 MiB).
- `crypto::RewindKey` — `from_bytes`, `generate`, `load_or_create(data_dir, secret_store)`, `seal`, `open`. Its `Debug` impl hides the key bytes.
- `views::data_rewind_dialog::DataRewindDialog`, `DataRewindEvent` (`Restored { worktree, object }`, `Closed`).

## How it works
Capture (on grid commit, in `tabular_grid.rs`):
1. Before `driver.apply_mutations`, call `capture_commit_snapshot` with the current loaded page (`page.result`) and `StagedChanges`.
2. Updates:
   - Group staged edits by PK.
   - Take `before` from the page row and `after` from the staged value.
   - Skip no-op edits, edits on rows that are also deleted, and pseudo-PKs (SQLite rowid, PG ctid).
   - A cell over 1 MiB is counted in `skipped_oversized` and skipped.
3. Deletes: snapshot all non-generated columns of the page row. If any value is over 1 MiB, the whole row is skipped.
4. Inserts are only counted (`inserted_count`). They are never reverted.
5. Only after the commit succeeds does `RewindStore::record` run, in `spawn_blocking`. It serializes to JSON, calls `seal`, inserts the row, then runs `prune_table` (50 per table) and `prune_all` (TTL + 32 MiB global, deleting the oldest first).

Review and restore (`DataRewindDialog`):
1. `load_snapshots` → `list_for_table` builds the timeline.
2. `select_snapshot`:
   - `load_payload` decrypts the payload.
   - `build_lookup_queries` builds the lookups, and each runs through `driver.execute_read`.
   - `evaluate_drift` classifies each row:
     - Update: if current equals `after` the row is Clean. If current equals `before` it is AlreadyRestored. Otherwise it is Drifted.
     - Update with the row gone: RowMissing.
     - Delete: if the PK is still absent the row is Clean. Otherwise it is PkConflict.
   - Only Clean rows start selected.
3. `toggle_row` lets the user opt in Drifted rows. Missing, PK-exists and already-restored rows cannot be selected.
4. `restore_selected`:
   - Refuses `AccessMode::ReadOnly`.
   - Builds mutations and calls `driver.apply_mutations(db, object, mutations)`.
   - On success it records `build_reverse_payload` as a new snapshot, emits `Restored` (the shell refreshes open table tabs), then emits `Closed`.

## Persistence & config
- Store: `<dirs::data_dir()>/manta/rewind.db` (`app_data_dir.join("rewind.db")` in `main.rs`). SQLite in WAL mode with `synchronous=NORMAL`. The file is created 0600 on Unix.
- Table `rewind_snapshots`:
  - Plaintext columns: `connection_id`, `database_name`, `object_name`, `engine`, `created_at_ms`, the counts, `byte_len`.
  - Encrypted column: `payload_blob`.
  - Indexed on (conn, db, object, time) and on time.
- Blob format: `[version=1][12-byte random nonce][ciphertext + 16-byte GCM tag]`. No AAD is used.
- Key lookup order:
  1. The OS keyring entry `data_rewind_key` (hex) via `KeyringSecretStore`.
  2. Otherwise `<data_dir>/manta/rewind.key` (hex, owner-only on Unix).
  3. If both fail, `main.rs` uses an ephemeral random key with `RewindStore::open_in_memory`, so snapshots last for this session only and nothing undecryptable is written to `rewind.db`.
- Pruning runs at `open` (TTL + byte budget) and after every `record`.

## Invariants & gotchas
- Fail-soft by design. If `rewind.db` cannot be opened, the store keeps `conn = None` and every call no-ops or returns an error. Rewind must never block a grid commit, and record errors are ignored (`let _ =`).
- Capture uses the loaded page as the "before" state. An edit to a row that is not in the current page is silently not captured.
- No drift re-check happens at apply time. Drift is evaluated when a snapshot is selected, so changes made between review and Restore are not detected (a TOCTOU gap). Restoring a Drifted row overwrites the newer values.
- Re-inserted deleted rows are not part of the reverse payload as deletes. Only `inserted_count` is bumped, so rewinding a restore does not remove re-inserted rows.
- Changing the key (keyring reset, deleted `rewind.key`) makes old blobs fail with "decryption failed (key mismatch or tampered)".
- Plaintext metadata reveals connection, database and table names plus change counts. Cell values are only inside the encrypted blob.
- PG column matching is case-sensitive; other engines are case-insensitive (`col_matches`). Keep this consistent with how the driver reports column names.
- `forget_connection` must be called when a connection is deleted, so snapshots are not orphaned.
- Bump `FORMAT_VERSION` in `crypto.rs` if the blob layout changes. `open` rejects unknown versions.

## Tests
- Unit tests: `mod tests` in `src/rewind/mod.rs`, `store.rs` (retention and eviction via `with_limits`, `open_in_memory`), and `crypto.rs`. Run: `cargo test -p manta-app --lib rewind::`.
- Integration tests: `crates/manta-app/tests/data_rewind.rs` covers end-to-end capture → record → drift → restore on SQLite and DuckDB. Run: `cargo test -p manta-app --test data_rewind`.
- Live PG and MySQL tests are `#[ignore]`d. They need `MANTA_TEST_PG_URL`, or `MANTA_TEST_MYSQL_URL` (optionally with `MANTA_TEST_MYSQL_ENGINE`). Run with `-- --ignored`.

## Common changes
- Capture a new kind of change, such as reverting inserts:
  - Extend `RewindPayload` with a `#[serde(default)]` field so old blobs still decode.
  - Fill it in `capture_commit_snapshot`.
  - Add a `ReviewKind` variant and handle it in `evaluate_drift`, `build_restore_mutations`, `build_reverse_payload` and `build_restore_preview_sql`.
- Change retention: edit `RETENTION_MS`, `MAX_SNAPSHOTS_PER_TABLE` and `MAX_TOTAL_BYTES` in `store.rs`, and update the store tests.
- Add a schema column to `rewind_snapshots`: `SCHEMA_SQL` only runs `CREATE TABLE IF NOT EXISTS`, so add an explicit `ALTER TABLE` migration in `open_file_db` for existing files.
- Re-check drift on Restore: in `restore_selected`, re-run `build_lookup_queries` + `evaluate_drift` and abort if any selected row changed state.
