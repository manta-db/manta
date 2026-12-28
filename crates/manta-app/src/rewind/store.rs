//! Encrypted local SQLite storage (`<data_dir>/manta/rewind.db`) for Data Rewind snapshots
//! with automatic 7-day TTL, 50-per-table, and 32 MiB global retention caps.

use crate::i18n::tr;
use crate::trf;
use std::path::Path;
use std::sync::Mutex;

use manta_core::connection::{EngineKind, WorktreeKey};
use rusqlite::{Connection, params};

use super::crypto::RewindKey;
use super::{RewindPayload, RewindSnapshotMeta};

/// Retention period: 7 days in milliseconds.
pub const RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// Maximum retained snapshots per `(connection_id, database, object)`.
pub const MAX_SNAPSHOTS_PER_TABLE: usize = 50;
/// Maximum total encrypted payload bytes retained across all tables (32 MiB).
pub const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS rewind_snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    connection_id TEXT NOT NULL,
    database_name TEXT NOT NULL,
    object_name TEXT NOT NULL,
    engine TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    update_count INTEGER NOT NULL,
    delete_count INTEGER NOT NULL,
    insert_count INTEGER NOT NULL,
    skipped_oversized INTEGER NOT NULL,
    byte_len INTEGER NOT NULL,
    payload_blob BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_rewind_table_time
    ON rewind_snapshots (connection_id, database_name, object_name, created_at_ms DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_rewind_created
    ON rewind_snapshots (created_at_ms ASC, id ASC);
";

/// Local encrypted store for Data Rewind snapshots.
/// All operations fail softly (logging and returning empty/err) if the database file could not
/// be opened, so Data Rewind never blocks normal database editing.
pub struct RewindStore {
    conn: Mutex<Option<Connection>>,
    key: RewindKey,
    max_per_table: usize,
    max_total_bytes: usize,
}

impl RewindStore {
    /// Opens or creates `db_path` (with `0600` permissions on Unix) and prunes expired snapshots.
    pub fn open(db_path: &Path, key: RewindKey, now_ms: u64) -> Self {
        let conn = open_file_db(db_path).inspect(|c| {
            let _ = prune_all(c, now_ms, MAX_TOTAL_BYTES);
        });
        match conn {
            Ok(c) => Self {
                conn: Mutex::new(Some(c)),
                key,
                max_per_table: MAX_SNAPSHOTS_PER_TABLE,
                max_total_bytes: MAX_TOTAL_BYTES,
            },
            Err(e) => {
                log::warn!("data rewind store unavailable at {}: {e}", db_path.display());
                Self {
                    conn: Mutex::new(None),
                    key,
                    max_per_table: MAX_SNAPSHOTS_PER_TABLE,
                    max_total_bytes: MAX_TOTAL_BYTES,
                }
            }
        }
    }

    /// In-memory store for tests, and the session-only fallback when no persistent key exists.
    pub fn open_in_memory(key: RewindKey) -> Self {
        let c = Connection::open_in_memory().expect("in-memory sqlite");
        c.execute_batch(SCHEMA_SQL).expect("init rewind schema");
        Self {
            conn: Mutex::new(Some(c)),
            key,
            max_per_table: MAX_SNAPSHOTS_PER_TABLE,
            max_total_bytes: MAX_TOTAL_BYTES,
        }
    }

    /// Overrides retention limits (used by tests to exercise eviction without huge fixtures).
    pub fn with_limits(mut self, max_per_table: usize, max_total_bytes: usize) -> Self {
        self.max_per_table = max_per_table;
        self.max_total_bytes = max_total_bytes;
        self
    }

    /// Encrypts and records `payload` for `(key, object)`, then enforces TTL, per-table, and
    /// global byte-budget limits.
    pub fn record(
        &self,
        wk: &WorktreeKey,
        object: &str,
        engine: EngineKind,
        payload: &RewindPayload,
        now_ms: u64,
    ) -> Result<i64, String> {
        let json = serde_json::to_vec(payload).map_err(|e| format!("encode rewind payload: {e}"))?;
        let blob = self.key.seal(&json)?;
        if blob.len() > self.max_total_bytes {
            return Err("rewind snapshot exceeds maximum local storage budget".into());
        }

        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = guard.as_ref() else {
            return Err("rewind store is unavailable".into());
        };
        let engine_str = serde_json::to_string(&engine).unwrap_or_else(|_| "\"Sqlite\"".into());
        conn.execute(
            "INSERT INTO rewind_snapshots \
             (connection_id, database_name, object_name, engine, created_at_ms, \
              update_count, delete_count, insert_count, skipped_oversized, byte_len, payload_blob) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                wk.connection_id,
                wk.database,
                object,
                engine_str,
                now_ms as i64,
                payload.updates.len() as i64,
                payload.deletes.len() as i64,
                payload.inserted_count as i64,
                payload.skipped_oversized as i64,
                blob.len() as i64,
                blob,
            ],
        )
        .map_err(|e| format!("insert rewind snapshot: {e}"))?;
        let id = conn.last_insert_rowid();

        let _ = prune_table(
            conn,
            &wk.connection_id,
            &wk.database,
            object,
            self.max_per_table,
        );
        let _ = prune_all(conn, now_ms, self.max_total_bytes);
        Ok(id)
    }

    /// Lists non-expired snapshots for `(wk, object)` newest first.
    pub fn list_for_table(
        &self,
        wk: &WorktreeKey,
        object: &str,
        now_ms: u64,
    ) -> Vec<RewindSnapshotMeta> {
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = guard.as_ref() else {
            return Vec::new();
        };
        let cutoff = now_ms.saturating_sub(RETENTION_MS) as i64;
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, created_at_ms, update_count, delete_count, insert_count, skipped_oversized, byte_len \
             FROM rewind_snapshots \
             WHERE connection_id = ?1 AND database_name = ?2 AND object_name = ?3 AND created_at_ms >= ?4 \
             ORDER BY created_at_ms DESC, id DESC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(
            params![wk.connection_id, wk.database, object, cutoff],
            |r| {
                Ok(RewindSnapshotMeta {
                    id: r.get(0)?,
                    created_at_ms: r.get::<_, i64>(1)?.max(0) as u64,
                    update_count: r.get::<_, i64>(2)?.max(0) as usize,
                    delete_count: r.get::<_, i64>(3)?.max(0) as usize,
                    insert_count: r.get::<_, i64>(4)?.max(0) as usize,
                    skipped_oversized: r.get::<_, i64>(5)?.max(0) as usize,
                    byte_len: r.get::<_, i64>(6)?.max(0) as usize,
                })
            },
        ) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    /// Counts non-expired snapshots for `(wk, object)`.
    pub fn count_for_table(&self, wk: &WorktreeKey, object: &str, now_ms: u64) -> usize {
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = guard.as_ref() else {
            return 0;
        };
        let cutoff = now_ms.saturating_sub(RETENTION_MS) as i64;
        conn.query_row(
            "SELECT COUNT(*) FROM rewind_snapshots \
             WHERE connection_id = ?1 AND database_name = ?2 AND object_name = ?3 AND created_at_ms >= ?4",
            params![wk.connection_id, wk.database, object, cutoff],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n.max(0) as usize)
        .unwrap_or(0)
    }

    /// Decrypts and decodes the payload of snapshot `id`.
    pub fn load_payload(&self, id: i64) -> Result<RewindPayload, String> {
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = guard.as_ref() else {
            return Err(tr("rewind store is unavailable").into());
        };
        let blob: Vec<u8> = conn
            .query_row(
                "SELECT payload_blob FROM rewind_snapshots WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(|e| trf!("load rewind snapshot {id}: {err}", id = id, err = e))?;
        let plain = self.key.open(&blob)?;
        serde_json::from_slice(&plain).map_err(|e| trf!("decode rewind payload: {err}", err = e))
    }

    /// Deletes all stored snapshots belonging to `connection_id`.
    pub fn forget_connection(&self, connection_id: &str) {
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conn) = guard.as_ref() {
            let _ = conn.execute(
                "DELETE FROM rewind_snapshots WHERE connection_id = ?1",
                params![connection_id],
            );
        }
    }
}

fn open_file_db(path: &Path) -> Result<Connection, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    if !path.exists() {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path);
    }
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
        .map_err(|e| e.to_string())?;
    conn.execute_batch(SCHEMA_SQL).map_err(|e| e.to_string())?;
    Ok(conn)
}

fn prune_table(
    conn: &Connection,
    connection_id: &str,
    database: &str,
    object: &str,
    max_per_table: usize,
) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM rewind_snapshots \
         WHERE connection_id = ?1 AND database_name = ?2 AND object_name = ?3 \
           AND id NOT IN ( \
             SELECT id FROM rewind_snapshots \
             WHERE connection_id = ?1 AND database_name = ?2 AND object_name = ?3 \
             ORDER BY created_at_ms DESC, id DESC LIMIT ?4 \
           )",
        params![connection_id, database, object, max_per_table as i64],
    )?;
    Ok(())
}

fn prune_all(conn: &Connection, now_ms: u64, max_total_bytes: usize) -> rusqlite::Result<()> {
    let cutoff = now_ms.saturating_sub(RETENTION_MS) as i64;
    conn.execute(
        "DELETE FROM rewind_snapshots WHERE created_at_ms < ?1",
        params![cutoff],
    )?;

    loop {
        let total: i64 = conn.query_row(
            "SELECT COALESCE(SUM(byte_len), 0) FROM rewind_snapshots",
            [],
            |r| r.get(0),
        )?;
        if total <= max_total_bytes as i64 {
            break;
        }
        let oldest: Option<i64> = conn
            .query_row(
                "SELECT id FROM rewind_snapshots ORDER BY created_at_ms ASC, id ASC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        let Some(id) = oldest else {
            break;
        };
        conn.execute("DELETE FROM rewind_snapshots WHERE id = ?1", params![id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rewind::{CellDelta, RowUpdateDelta};
    use manta_core::driver::Value;

    fn sample_payload(val: &str) -> RewindPayload {
        RewindPayload {
            updates: vec![RowUpdateDelta {
                primary_key: vec![("id".into(), Value::Int(1))],
                changes: vec![CellDelta {
                    column: "name".into(),
                    before: Value::Text(val.into()),
                    after: Value::Text("after".into()),
                }],
            }],
            deletes: Vec::new(),
            inserted_count: 0,
            skipped_oversized: 0,
        }
    }

    #[test]
    fn enforces_ttl_per_table_cap_global_bytes_and_forget() {
        let store = RewindStore::open_in_memory(RewindKey::from_bytes([7; 32])).with_limits(3, 5000);
        let wk = WorktreeKey::new("c1", "app");
        let t0 = RETENTION_MS + 10_000;

        // Record 4 snapshots on the same table -> only newest 3 survive.
        for i in 0..4u64 {
            store
                .record(
                    &wk,
                    "users",
                    EngineKind::Postgres,
                    &sample_payload(&format!("v{i}")),
                    t0 + i * 1000,
                )
                .unwrap();
        }
        let list = store.list_for_table(&wk, "users", t0 + 5000);
        assert_eq!(list.len(), 3);
        let newest = store.load_payload(list[0].id).unwrap();
        assert_eq!(newest.updates[0].changes[0].before, Value::Text("v3".into()));

        // Advancing past 7 days hides and prunes old entries.
        let future = t0 + RETENTION_MS + 100_000;
        assert_eq!(store.count_for_table(&wk, "users", future), 0);
        store
            .record(
                &wk,
                "users",
                EngineKind::Postgres,
                &sample_payload("fresh"),
                future,
            )
            .unwrap();
        assert_eq!(store.list_for_table(&wk, "users", future).len(), 1);

        // Global byte cap evicts oldest snapshots.
        let tight = RewindStore::open_in_memory(RewindKey::from_bytes([8; 32])).with_limits(50, 420);
        let big = "x".repeat(120);
        for i in 0..5u64 {
            tight
                .record(
                    &wk,
                    "logs",
                    EngineKind::Sqlite,
                    &sample_payload(&format!("{i}-{big}")),
                    t0 + i,
                )
                .unwrap();
        }
        let remaining = tight.list_for_table(&wk, "logs", t0 + 10);
        assert!(remaining.len() < 5 && !remaining.is_empty());

        // Forget connection wipes all snapshots for that connection.
        store.forget_connection("c1");
        assert_eq!(store.count_for_table(&wk, "users", future), 0);
    }
}
