//! Native single-file DuckDB backup & restore using `DuckDbDriver` and
//! `ConnectionManager::begin_maintenance`.
//!
//! Security invariant: `DuckDbDriver::connect` always keeps `enable_external_access(false)`
//! and `enable_autoload_extension(false)` disabled. Never weaken those flags here.

use crate::i18n::tr;
use crate::trf;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use manta_core::connection::{AccessMode, ConnectionConfig, ResolvedSecrets};
use manta_core::driver::{DriverAdapter as _, DriverProvider as _};
use manta_drivers::duckdb::DuckDbDriver;
use manta_drivers::manager::ConnectionManager;

use super::{
    BackupError, BackupFormat, BackupOptions, BackupProgress, BackupSummary, RestoreFormat,
    RestoreSummary, copy_file_with_cancel, next_pre_restore_backup_path, sibling_temp_path,
};

const DUCKDB_MAGIC: &[u8; 4] = b"DUCK";
const DUCKDB_MAGIC_OFFSET: usize = 8;
const DUCKDB_HEADER_MIN_LEN: usize = DUCKDB_MAGIC_OFFSET + DUCKDB_MAGIC.len();

/// Returns `true` when `bytes` contains the DuckDB magic bytes (`b"DUCK"`) at offset `8..12`.
pub fn is_duckdb_magic(bytes: &[u8]) -> bool {
    bytes.len() >= DUCKDB_HEADER_MIN_LEN && &bytes[DUCKDB_MAGIC_OFFSET..DUCKDB_HEADER_MIN_LEN] == DUCKDB_MAGIC
}

fn is_duckdb_memory_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case(":memory:")
        || trimmed.eq_ignore_ascii_case("file::memory:")
}

fn validate_duckdb_target(cfg: &ConnectionConfig) -> Result<PathBuf, BackupError> {
    let Some(path) = cfg.file_path.as_ref() else {
        return Err(BackupError::InvalidOptions(
            tr("DuckDB connection has no database file path").into(),
        ));
    };
    if is_duckdb_memory_path(path) {
        return Err(BackupError::InMemoryUnsupported);
    }
    Ok(path.clone())
}

fn duckdb_wal_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".wal");
    PathBuf::from(os)
}

fn duckdb_wal_lock_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(".wal.lck");
    PathBuf::from(os)
}

fn has_nonempty_wal(db_path: &Path) -> bool {
    duckdb_wal_path(db_path)
        .metadata()
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

/// Removes a staging temporary file on drop unless disarmed after an atomic rename.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new(""))
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn verify_staged_duckdb_magic(tmp: &Path, invalid_msg: &str) -> Result<(), BackupError> {
    match has_duckdb_magic_file(tmp) {
        Ok(true) => Ok(()),
        Ok(false) => {
            let _ = std::fs::remove_file(tmp);
            Err(BackupError::UnsupportedFormat(invalid_msg.into()))
        }
        Err(err) => {
            let _ = std::fs::remove_file(tmp);
            Err(err)
        }
    }
}

async fn checkpoint_pending_wal(
    cfg: &ConnectionConfig,
    db_path: &Path,
    progress: &BackupProgress,
    log_message: &str,
) -> Result<(), BackupError> {
    if !db_path.is_file() || !has_nonempty_wal(db_path) {
        return Ok(());
    }
    progress.push_log(log_message, &[]);
    // `DuckDbDriver::connect` enforces `enable_external_access(false)` and
    // `enable_autoload_extension(false)`.
    let driver = DuckDbDriver::connect(cfg, &ResolvedSecrets::default())
        .await
        .map_err(|e| {
            BackupError::Io(trf!("cannot open DuckDB file to checkpoint pending WAL: {err}", err = e))
        })?;
    let ckpt_res = driver.execute_write("main", "CHECKPOINT").await;
    let close_res = driver.close().await;
    ckpt_res.map_err(|e| BackupError::Io(trf!("DuckDB WAL checkpoint failed: {err}", err = e)))?;
    close_res.map_err(|e| {
        BackupError::Io(trf!("cannot close DuckDB after WAL checkpoint: {err}", err = e))
    })?;
    Ok(())
}

fn has_duckdb_magic_file(path: &Path) -> Result<bool, BackupError> {
    let mut f =
        File::open(path).map_err(|e| BackupError::Io(trf!("cannot open DuckDB file: {err}", err = e)))?;
    let mut header = [0u8; 32];
    let n = f
        .read(&mut header)
        .map_err(|e| BackupError::Io(trf!("cannot read DuckDB header: {err}", err = e)))?;
    Ok(is_duckdb_magic(&header[..n]))
}

fn validate_duckdb_backup_input(path: &Path) -> Result<(), BackupError> {
    let meta = std::fs::metadata(path)
        .map_err(|e| BackupError::Io(trf!("cannot read backup file: {err}", err = e)))?;
    if !meta.is_file() {
        return Err(BackupError::UnsupportedFormat(
            tr("Selected backup path is not a regular file").into(),
        ));
    }
    if !has_duckdb_magic_file(path)? {
        return Err(BackupError::UnsupportedFormat(
            tr("File does not have a valid DuckDB database header (missing DUCK magic)").into(),
        ));
    }
    Ok(())
}

fn create_pre_restore_snapshot(db_path: &Path, progress: &BackupProgress) -> Option<PathBuf> {
    if !db_path.is_file() {
        return None;
    }
    let bak_path = next_pre_restore_backup_path(db_path);
    if std::fs::copy(db_path, &bak_path).is_err() {
        let _ = std::fs::remove_file(&bak_path);
        return None;
    }

    // If a non-empty WAL still exists (e.g. checkpoint failed because the live DB is corrupt),
    // preserve `<bak_path>.wal` alongside the snapshot so no uncheckpointed data is lost.
    if has_nonempty_wal(db_path) {
        let wal_path = duckdb_wal_path(db_path);
        let bak_wal_path = duckdb_wal_path(&bak_path);
        if std::fs::copy(&wal_path, &bak_wal_path).is_err() {
            let _ = std::fs::remove_file(&bak_wal_path);
        }
    }

    progress.push_log(
        &trf!("Saved pre-restore snapshot: {path}", path = bak_path.display()),
        &[],
    );
    Some(bak_path)
}

/// Stashes any stale `<target>.wal` / `<target>.wal.lck` sidecars beside `db_path` so they are
/// removed before replacement and can be restored if the final atomic rename fails.
struct SidecarStash {
    stashed: Vec<(PathBuf, PathBuf)>,
}

impl SidecarStash {
    fn stash(db_path: &Path) -> Self {
        let mut stashed = Vec::new();
        for orig in [duckdb_wal_path(db_path), duckdb_wal_lock_path(db_path)] {
            if orig.exists() {
                let tmp = sibling_temp_path(&orig, "wal-stash");
                if std::fs::rename(&orig, &tmp).is_ok() {
                    stashed.push((orig, tmp));
                } else {
                    let _ = std::fs::remove_file(&orig);
                }
            }
        }
        Self { stashed }
    }

    fn discard(self) {
        for (_, tmp) in self.stashed {
            let _ = std::fs::remove_file(tmp);
        }
    }

    fn rollback(self) {
        for (orig, tmp) in self.stashed {
            let _ = std::fs::rename(tmp, orig);
        }
    }
}

/// Runs a native single-file DuckDB backup (checkpoints any active handle, enters exclusive
/// maintenance mode, atomically copies the `.duckdb` file, and verifies `DUCK` magic).
pub async fn run_duckdb_backup(
    cfg: &ConnectionConfig,
    manager: &ConnectionManager,
    output_path: &Path,
    opts: &BackupOptions,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
) -> Result<BackupSummary, BackupError> {
    let started = Instant::now();
    if cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }
    if opts.format != BackupFormat::DuckDbFile {
        return Err(BackupError::UnsupportedFormat(trf!("{format} format is not supported for DuckDB", format = opts.format.label())));
    }

    let db_path = validate_duckdb_target(cfg)?;
    if !db_path.is_file() {
        return Err(BackupError::Io(trf!("DuckDB database file not found: {path}", path = db_path.display())));
    }

    // Flush WAL via the active cached driver if connected, then drop our `Arc` before entering
    // maintenance so `begin_maintenance` can close the driver cleanly without waiting on us.
    if manager.is_connected(&cfg.id) {
        progress.push_log(tr("Checkpointing active DuckDB connection…"), &[]);
        if let Ok(driver) = manager.driver(&cfg.id).await {
            if let Err(err) = driver.execute_write("main", "CHECKPOINT").await {
                progress.push_log(&trf!("Pre-close checkpoint skipped: {err}", err = err), &[]);
            }
            drop(driver);
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }

    let guard = manager
        .begin_maintenance(&cfg.id)
        .await
        .map_err(|e| BackupError::Io(e.to_string()))?;

    if cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }

    // If an uncheckpointed WAL still remains on disk (e.g. from an earlier crash while no
    // connection was cached), replay and flush it safely through `DuckDbDriver` (preserving
    // `enable_external_access(false)`).
    checkpoint_pending_wal(
        cfg,
        &db_path,
        progress,
        tr("Replaying pending DuckDB WAL before backup…"),
    )
    .await?;

    let out = output_path.to_path_buf();
    let progress = progress.clone();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let _guard_keepalive = guard;
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        if let Some(parent) = out.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| BackupError::Io(trf!("cannot create output directory: {err}", err = e)))?;
        }

        progress.push_log(tr("Copying DuckDB database file…"), &[]);
        let mut tmp_guard = TempFileGuard::new(sibling_temp_path(&out, "backup"));
        let bytes_written = copy_file_with_cancel(&db_path, tmp_guard.path(), &progress, &cancel)?;
        verify_staged_duckdb_magic(
            tmp_guard.path(),
            tr("Backup verification failed: output file does not have a valid DuckDB header (missing DUCK magic)"),
        )?;

        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }

        std::fs::rename(tmp_guard.path(), &out).map_err(|e| {
            BackupError::Io(trf!("cannot finalize DuckDB backup file: {err}", err = e))
        })?;
        tmp_guard.disarm();

        progress.push_log(tr("DuckDB file backup completed."), &[]);
        Ok(BackupSummary {
            output_path: out,
            bytes_written,
            elapsed_ms: started.elapsed().as_millis() as u64,
            keys: None,
            notice: None,
        })
    })
    .await
    .map_err(|e| BackupError::Io(trf!("DuckDB backup task failed: {err}", err = e)))?
}

/// Runs a native single-file DuckDB restore (validates `DUCK` magic before touching the live DB,
/// acquires exclusive maintenance mode, stages via temp file, checkpoints pending WAL before
/// snapshotting, cleans stale `.wal`/`.wal.lck`, and atomically replaces the target database file).
pub async fn run_duckdb_restore(
    cfg: &ConnectionConfig,
    manager: &ConnectionManager,
    input_path: &Path,
    format: RestoreFormat,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
) -> Result<RestoreSummary, BackupError> {
    let started = Instant::now();
    if cfg.access_mode == AccessMode::ReadOnly {
        return Err(BackupError::ReadOnlyConnection);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }
    if format != RestoreFormat::DuckDbFile {
        return Err(BackupError::UnsupportedFormat(trf!("{format} cannot be restored into DuckDB", format = format.label())));
    }

    let db_path = validate_duckdb_target(cfg)?;
    // Validate magic header BEFORE entering maintenance or touching the live DB.
    validate_duckdb_backup_input(input_path)?;

    let guard = Arc::new(
        manager
            .begin_maintenance(&cfg.id)
            .await
            .map_err(|e| BackupError::Io(e.to_string()))?,
    );

    // Stage and validate the incoming backup file before mutating the live DB or its WAL.
    let input = input_path.to_path_buf();
    let db_for_stage = db_path.clone();
    let progress_stage = progress.clone();
    let cancel_stage = cancel.clone();
    let guard_stage = Arc::clone(&guard);
    let (mut tmp_guard, bytes_read) = tokio::task::spawn_blocking(move || {
        let _guard_keepalive = guard_stage;
        if cancel_stage.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        if let Some(parent) = db_for_stage.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| BackupError::Io(trf!("cannot create database directory: {err}", err = e)))?;
        }

        progress_stage.push_log(tr("Staging DuckDB backup file…"), &[]);
        let tmp_guard = TempFileGuard::new(sibling_temp_path(&db_for_stage, "restore"));
        let bytes_read =
            copy_file_with_cancel(&input, tmp_guard.path(), &progress_stage, &cancel_stage)?;
        verify_staged_duckdb_magic(
            tmp_guard.path(),
            tr("Staged backup file does not have a valid DuckDB database header"),
        )?;
        Ok((tmp_guard, bytes_read))
    })
    .await
    .map_err(|e| BackupError::Io(trf!("DuckDB restore staging task failed: {err}", err = e)))??;

    if cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }

    // Flush any uncheckpointed `.wal` before taking the pre-restore snapshot so WAL changes are
    // preserved in `.bak`. If checkpointing fails (corrupt live DB), `create_pre_restore_snapshot`
    // copies `<db_path>.wal` alongside `<bak_path>.wal`.
    if let Err(err) = checkpoint_pending_wal(
        cfg,
        &db_path,
        progress,
        tr("Replaying pending DuckDB WAL before pre-restore snapshot…"),
    )
    .await
    {
        progress.push_log(
            &trf!("Pre-restore DuckDB WAL checkpoint failed ({err}); preserving raw .wal alongside snapshot", err = err),
            &[],
        );
    }

    let input_final = input_path.to_path_buf();
    let progress_final = progress.clone();
    let cancel_final = cancel.clone();
    let guard_final = Arc::clone(&guard);
    tokio::task::spawn_blocking(move || {
        let _guard_keepalive = guard_final;
        if cancel_final.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }

        let pre_restore_backup = create_pre_restore_snapshot(&db_path, &progress_final);
        let sidecars = SidecarStash::stash(&db_path);

        if let Err(err) = std::fs::rename(tmp_guard.path(), &db_path) {
            drop(tmp_guard);
            sidecars.rollback();
            return Err(BackupError::Io(trf!("cannot replace DuckDB database file: {err}", err = err)));
        }
        tmp_guard.disarm();
        sidecars.discard();

        progress_final.push_log(tr("DuckDB database file restored."), &[]);
        Ok(RestoreSummary {
            input_path: input_final,
            bytes_read,
            elapsed_ms: started.elapsed().as_millis() as u64,
            pre_restore_backup,
            keys: None,
        })
    })
    .await
    .map_err(|e| BackupError::Io(trf!("DuckDB restore task failed: {err}", err = e)))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use manta_core::connection::{AccessMode, EngineKind, EnvTag, ResolvedSecrets, WorktreeKey};
    use manta_core::driver::{DriverAdapter, DriverProvider, DriverRegistry, Value};
    use manta_drivers::duckdb::DuckDbDriver;
    use manta_drivers::register_builtin_drivers;
    use manta_drivers::ssh::SshTunnelManager;
    use manta_drivers::store::{ConnectionStore, InMemorySecretStore};

    use crate::backup::run::{BackupContext, run_backup, run_restore};
    use crate::backup::{BackupFormat, RestoreOptions, probe_restore_file};

    fn setup_duckdb_env(
        dir: &Path,
        file_path: Option<&Path>,
    ) -> (
        ConnectionConfig,
        Arc<ConnectionStore>,
        Arc<ConnectionManager>,
        Arc<SshTunnelManager>,
    ) {
        let store = Arc::new(ConnectionStore::new(
            dir.join("connections.json"),
            Arc::new(InMemorySecretStore::default()),
        ));
        let mut cfg = ConnectionConfig::new("duck", EngineKind::DuckDb, EnvTag::Local);
        cfg.file_path = file_path.map(Path::to_path_buf);
        let saved = store.save(cfg, ResolvedSecrets::default()).unwrap();

        let ssh = Arc::new(SshTunnelManager::with_default_paths(dir));
        let mut registry = DriverRegistry::new();
        register_builtin_drivers(&mut registry, ssh.clone());
        let manager = Arc::new(ConnectionManager::new(registry, store.clone()));
        (saved, store, manager, ssh)
    }

    #[test]
    fn is_duckdb_magic_checks_offset_8_to_12() {
        assert!(!is_duckdb_magic(b""));
        assert!(!is_duckdb_magic(b"DUCK"));
        assert!(!is_duckdb_magic(b"01234567DUC"));
        assert!(!is_duckdb_magic(b"DUCK0123456789ab"));
        assert!(!is_duckdb_magic(b"SQLite format 3\0"));

        let mut valid_exact = [0u8; 12];
        valid_exact[8..12].copy_from_slice(b"DUCK");
        assert!(is_duckdb_magic(&valid_exact));

        let mut valid_longer = vec![0x5Au8; 64];
        valid_longer[8..12].copy_from_slice(b"DUCK");
        assert!(is_duckdb_magic(&valid_longer));
    }

    #[tokio::test]
    async fn duckdb_backup_and_restore_round_trips_table_data_and_rejects_invalid_magic_header() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("analytics.duckdb");
        let (cfg, _store, manager, _ssh) = setup_duckdb_env(dir.path(), Some(&db_path));

        // Seed data through the live ConnectionManager driver (leaves connection cached & open).
        {
            let driver = manager.driver(&cfg.id).await.unwrap();
            driver
                .execute_write(
                    "main",
                    "CREATE TABLE items (id INTEGER PRIMARY KEY, label VARCHAR); \
                     INSERT INTO items VALUES (1, 'alpha'), (2, 'beta')",
                )
                .await
                .unwrap();
        }
        assert!(manager.is_connected(&cfg.id));

        // Run single-file backup while connection was active.
        let backup_path = dir.path().join("backups/analytics_bak.duckdb");
        let opts = BackupOptions::default_for(EngineKind::DuckDb);
        let progress = BackupProgress::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let sum = run_duckdb_backup(
            &cfg,
            &manager,
            &backup_path,
            &opts,
            &progress,
            &cancel,
        )
        .await
        .unwrap();
        assert!(sum.bytes_written >= 12);
        assert!(backup_path.is_file());

        // Backup file has valid DuckDB header (`DUCK` at bytes 8..12) and probes cleanly.
        let header = std::fs::read(&backup_path).unwrap();
        assert!(is_duckdb_magic(&header));
        let probe = probe_restore_file(&backup_path, EngineKind::DuckDb).unwrap();
        assert_eq!(probe.format, RestoreFormat::DuckDbFile);
        assert!(probe_restore_file(&backup_path, EngineKind::Postgres).is_err());

        // Mutate the live database so we can verify restore and rejection safety.
        {
            let driver = manager.driver(&cfg.id).await.unwrap();
            driver
                .execute_write("main", "DELETE FROM items; INSERT INTO items VALUES (99, 'mutated')")
                .await
                .unwrap();
        }

        // Corrupt / text / wrong-magic files must be rejected BEFORE touching the live DB.
        let corrupt_path = dir.path().join("corrupt.duckdb");
        std::fs::write(&corrupt_path, b"NOT A DUCKDB DATABASE FILE").unwrap();
        assert!(probe_restore_file(&corrupt_path, EngineKind::DuckDb).is_err());
        let err = run_duckdb_restore(
            &cfg,
            &manager,
            &corrupt_path,
            RestoreFormat::DuckDbFile,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, BackupError::UnsupportedFormat(_)), "{err:?}");

        // Live DB must still contain the mutated row (untouched by failed restore).
        {
            let driver = manager.driver(&cfg.id).await.unwrap();
            let res = driver
                .execute_read("main", "SELECT id, label FROM items ORDER BY id", None)
                .await
                .unwrap();
            assert_eq!(res.rows, vec![vec![Value::Int(99), Value::Text("mutated".into())]]);
        }

        // Close the live handle before planting fake WAL/lock files: on Windows DuckDB holds an
        // exclusive OS lock on `<db>.wal` while connected (ERROR_SHARING_VIOLATION / code 32).
        let _ = manager.disconnect(&cfg.id).await;

        // Plant stale WAL/lock siblings to verify restore cleans them up.
        let stale_wal = duckdb_wal_path(&db_path);
        std::fs::write(&stale_wal, b"stale-wal-bytes").unwrap();
        let stale_lck = duckdb_wal_lock_path(&db_path);
        std::fs::write(&stale_lck, b"lock").unwrap();

        // Restore from valid backup.
        let restore_sum = run_duckdb_restore(
            &cfg,
            &manager,
            &backup_path,
            RestoreFormat::DuckDbFile,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap();
        assert!(
            restore_sum
                .pre_restore_backup
                .as_ref()
                .is_some_and(|p| p.is_file())
        );
        assert!(!stale_wal.exists());
        assert!(!stale_lck.exists());

        // Reconnect and assert original rows are restored.
        let driver = manager.driver(&cfg.id).await.unwrap();
        let restored = driver
            .execute_read("main", "SELECT id, label FROM items ORDER BY id", None)
            .await
            .unwrap();
        assert_eq!(
            restored.rows,
            vec![
                vec![Value::Int(1), Value::Text("alpha".into())],
                vec![Value::Int(2), Value::Text("beta".into())],
            ]
        );
    }

    #[tokio::test]
    async fn duckdb_backup_rejects_in_memory_missing_file_and_invalid_format() {
        let dir = tempfile::tempdir().unwrap();
        let (mem_cfg, _s, manager, _ssh) = setup_duckdb_env(dir.path(), Some(Path::new(":memory:")));
        let opts = BackupOptions::default_for(EngineKind::DuckDb);
        let cancel = Arc::new(AtomicBool::new(false));

        let err = run_duckdb_backup(
            &mem_cfg,
            &manager,
            &dir.path().join("mem.duckdb"),
            &opts,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert_eq!(err, BackupError::InMemoryUnsupported);

        let (no_path_cfg, _s2, manager2, _ssh2) = setup_duckdb_env(dir.path(), None);
        let err2 = run_duckdb_backup(
            &no_path_cfg,
            &manager2,
            &dir.path().join("none.duckdb"),
            &opts,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(err2, BackupError::InvalidOptions(_)), "{err2:?}");

        let missing_path = dir.path().join("does_not_exist.duckdb");
        let (missing_cfg, _s3, manager3, _ssh3) = setup_duckdb_env(dir.path(), Some(&missing_path));
        let err3 = run_duckdb_backup(
            &missing_cfg,
            &manager3,
            &dir.path().join("out.duckdb"),
            &opts,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(err3, BackupError::Io(_)), "{err3:?}");
        assert!(!missing_path.exists());

        let mut wrong_opts = opts;
        wrong_opts.format = BackupFormat::SqliteFile;
        let err4 = run_duckdb_backup(
            &missing_cfg,
            &manager3,
            &dir.path().join("out.db"),
            &wrong_opts,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(err4, BackupError::UnsupportedFormat(_)), "{err4:?}");
    }

    #[tokio::test]
    async fn duckdb_restore_rejects_read_only_and_in_memory_and_short_files() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("ro.duckdb");
        let (mut ro_cfg, _s, manager, _ssh) = setup_duckdb_env(dir.path(), Some(&db_path));
        ro_cfg.access_mode = AccessMode::ReadOnly;
        let mut valid = vec![0u8; 32];
        valid[8..12].copy_from_slice(b"DUCK");
        let valid_file = dir.path().join("valid.duckdb");
        std::fs::write(&valid_file, &valid).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));

        let err = run_duckdb_restore(
            &ro_cfg,
            &manager,
            &valid_file,
            RestoreFormat::DuckDbFile,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert_eq!(err, BackupError::ReadOnlyConnection);

        let (mem_cfg, _s2, manager2, _ssh2) = setup_duckdb_env(dir.path(), Some(Path::new(":memory:")));
        let err2 = run_duckdb_restore(
            &mem_cfg,
            &manager2,
            &valid_file,
            RestoreFormat::DuckDbFile,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert_eq!(err2, BackupError::InMemoryUnsupported);

        let (rw_cfg, _s3, manager3, _ssh3) = setup_duckdb_env(dir.path(), Some(&db_path));
        let short_file = dir.path().join("short.duckdb");
        std::fs::write(&short_file, b"DUCK").unwrap();
        let err3 = run_duckdb_restore(
            &rw_cfg,
            &manager3,
            &short_file,
            RestoreFormat::DuckDbFile,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(err3, BackupError::UnsupportedFormat(_)), "{err3:?}");
    }

    #[tokio::test]
    async fn run_backup_and_run_restore_orchestrate_built_in_duckdb() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("orch.duckdb");
        let (cfg, store, manager, ssh) = setup_duckdb_env(dir.path(), Some(&db_path));

        {
            let drv = DuckDbDriver::connect(&cfg, &ResolvedSecrets::default())
                .await
                .unwrap();
            drv.execute_write("main", "CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (42)")
                .await
                .unwrap();
            drv.close().await.unwrap();
        }

        let backup_path = dir.path().join("orch_bak.duckdb");
        let bk_ctx = BackupContext {
            worktree: WorktreeKey::new(cfg.id.clone(), "main"),
            store: store.clone(),
            manager: manager.clone(),
            ssh: ssh.clone(),
            data_dir: dir.path().join("data"),
            progress: BackupProgress::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            connection: cfg.clone(),
        };
        let bk_sum = run_backup(
            bk_ctx,
            backup_path.clone(),
            BackupOptions::default_for(EngineKind::DuckDb),
        )
        .await
        .unwrap();
        assert_eq!(bk_sum.output_path, backup_path);

        // Mutate live DB.
        {
            let driver = manager.driver(&cfg.id).await.unwrap();
            driver.execute_write("main", "DELETE FROM t").await.unwrap();
        }

        // Orchestrator rejects non-DuckDB restore files before modifying live DB.
        let text_file = dir.path().join("bad.sql");
        std::fs::write(&text_file, b"SELECT 1;\n").unwrap();
        let bad_ctx = BackupContext {
            worktree: WorktreeKey::new(cfg.id.clone(), "main"),
            store: store.clone(),
            manager: manager.clone(),
            ssh: ssh.clone(),
            data_dir: dir.path().join("data"),
            progress: BackupProgress::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            connection: cfg.clone(),
        };
        let bad_err = run_restore(bad_ctx, text_file, RestoreOptions::default())
            .await
            .unwrap_err();
        assert!(matches!(bad_err, BackupError::UnsupportedFormat(_)), "{bad_err:?}");

        // Restore valid backup via orchestrator.
        let rs_ctx = BackupContext {
            worktree: WorktreeKey::new(cfg.id.clone(), "main"),
            store,
            manager: manager.clone(),
            ssh,
            data_dir: dir.path().join("data"),
            progress: BackupProgress::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            connection: cfg.clone(),
        };
        run_restore(rs_ctx, backup_path, RestoreOptions::default())
            .await
            .unwrap();

        let driver = manager.driver(&cfg.id).await.unwrap();
        let qr = driver
            .execute_read("main", "SELECT n FROM t", None)
            .await
            .unwrap();
        assert_eq!(qr.rows, vec![vec![Value::Int(42)]]);
    }

    #[tokio::test]
    async fn duckdb_backup_and_restore_respect_cancel_flag() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("cancel.duckdb");
        let (cfg, _store, manager, _ssh) = setup_duckdb_env(dir.path(), Some(&db_path));

        {
            let drv = DuckDbDriver::connect(&cfg, &ResolvedSecrets::default())
                .await
                .unwrap();
            drv.execute_write("main", "CREATE TABLE c (id INTEGER); INSERT INTO c VALUES (7)")
                .await
                .unwrap();
            drv.close().await.unwrap();
        }

        let cancelled = Arc::new(AtomicBool::new(true));
        let out = dir.path().join("cancelled.duckdb");
        let err = run_duckdb_backup(
            &cfg,
            &manager,
            &out,
            &BackupOptions::default_for(EngineKind::DuckDb),
            &BackupProgress::new(),
            &cancelled,
        )
        .await
        .unwrap_err();
        assert_eq!(err, BackupError::Cancelled);
        assert!(!out.exists());

        // Create a valid backup first, then test cancelled restore leaves DB untouched.
        cancelled.store(false, Ordering::Relaxed);
        run_duckdb_backup(
            &cfg,
            &manager,
            &out,
            &BackupOptions::default_for(EngineKind::DuckDb),
            &BackupProgress::new(),
            &cancelled,
        )
        .await
        .unwrap();

        {
            let driver = manager.driver(&cfg.id).await.unwrap();
            driver
                .execute_write("main", "UPDATE c SET id = 999")
                .await
                .unwrap();
        }

        cancelled.store(true, Ordering::Relaxed);
        let rs_err = run_duckdb_restore(
            &cfg,
            &manager,
            &out,
            RestoreFormat::DuckDbFile,
            &BackupProgress::new(),
            &cancelled,
        )
        .await
        .unwrap_err();
        assert_eq!(rs_err, BackupError::Cancelled);

        let driver = manager.driver(&cfg.id).await.unwrap();
        let qr = driver
            .execute_read("main", "SELECT id FROM c", None)
            .await
            .unwrap();
        assert_eq!(qr.rows, vec![vec![Value::Int(999)]]);
    }

    #[tokio::test]
    async fn duckdb_backup_rejects_corrupt_source_file_without_leaving_output() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("not_duckdb.duckdb");
        std::fs::write(&db_path, b"corrupt plain text bytes").unwrap();
        let (cfg, _store, manager, _ssh) = setup_duckdb_env(dir.path(), Some(&db_path));

        let out = dir.path().join("out.duckdb");
        let err = run_duckdb_backup(
            &cfg,
            &manager,
            &out,
            &BackupOptions::default_for(EngineKind::DuckDb),
            &BackupProgress::new(),
            &Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, BackupError::UnsupportedFormat(_)), "{err:?}");
        assert!(!out.exists());
    }

    #[tokio::test]
    async fn duckdb_restore_preserves_uncheckpointed_wal_in_pre_restore_snapshot_and_cleans_temps() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("wal_live.duckdb");
        let (cfg, _store, manager, _ssh) = setup_duckdb_env(dir.path(), Some(&db_path));

        // 1. Seed baseline data and create a clean backup.
        {
            let drv = DuckDbDriver::connect(&cfg, &ResolvedSecrets::default())
                .await
                .unwrap();
            drv.execute_write(
                "main",
                "CREATE TABLE items (id INTEGER, label VARCHAR); \
                 INSERT INTO items VALUES (1, 'baseline'); \
                 CHECKPOINT;",
            )
            .await
            .unwrap();
            drv.close().await.unwrap();
        }
        let backup_path = dir.path().join("baseline.duckdb");
        let cancel = Arc::new(AtomicBool::new(false));
        run_duckdb_backup(
            &cfg,
            &manager,
            &backup_path,
            &BackupOptions::default_for(EngineKind::DuckDb),
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap();

        // 2. Write a new row without checkpointing on shutdown so the change resides only in `.wal`.
        let wal_path = duckdb_wal_path(&db_path);
        {
            let drv = DuckDbDriver::connect(&cfg, &ResolvedSecrets::default())
                .await
                .unwrap();
            drv.execute_write("main", "PRAGMA disable_checkpoint_on_shutdown")
                .await
                .unwrap();
            drv.execute_write("main", "INSERT INTO items VALUES (2, 'uncheckpointed-wal')")
                .await
                .unwrap();
            drv.close().await.unwrap();
        }
        assert!(
            wal_path.metadata().is_ok_and(|m| m.len() > 0),
            "expected non-empty uncheckpointed .wal at {}",
            wal_path.display()
        );

        // Sanity check: a raw copy of `db_path` without replaying `.wal` does NOT have row 2.
        let raw_probe = dir.path().join("raw_probe.duckdb");
        std::fs::copy(&db_path, &raw_probe).unwrap();
        {
            let mut probe_cfg = ConnectionConfig::new("probe", EngineKind::DuckDb, EnvTag::Local);
            probe_cfg.file_path = Some(raw_probe.clone());
            let probe_drv = DuckDbDriver::connect(&probe_cfg, &ResolvedSecrets::default())
                .await
                .unwrap();
            let qr = probe_drv
                .execute_read("main", "SELECT count(*) FROM items WHERE id = 2", None)
                .await
                .unwrap();
            probe_drv.close().await.unwrap();
            assert_eq!(
                qr.rows,
                vec![vec![Value::Int(0)]],
                "expected raw db_path copy to lack WAL-only row"
            );
        }
        let _ = std::fs::remove_file(&raw_probe);

        // 3. Restore from `baseline.duckdb`. The pre-restore `.bak` snapshot MUST preserve row 2!
        let restore_sum = run_duckdb_restore(
            &cfg,
            &manager,
            &backup_path,
            RestoreFormat::DuckDbFile,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap();

        let bak_path = restore_sum
            .pre_restore_backup
            .expect("expected pre-restore snapshot path");
        assert!(bak_path.is_file());
        assert!(!wal_path.exists());

        // Verify the restored live DB contains only baseline row 1.
        {
            let drv = manager.driver(&cfg.id).await.unwrap();
            let live_rows = drv
                .execute_read("main", "SELECT id, label FROM items ORDER BY id", None)
                .await
                .unwrap();
            assert_eq!(
                live_rows.rows,
                vec![vec![Value::Int(1), Value::Text("baseline".into())]]
            );
        }

        // Verify the `.bak` snapshot contains BOTH baseline row 1 and uncheckpointed WAL row 2.
        {
            let mut bak_cfg = ConnectionConfig::new("bak", EngineKind::DuckDb, EnvTag::Local);
            bak_cfg.file_path = Some(bak_path);
            let bak_drv = DuckDbDriver::connect(&bak_cfg, &ResolvedSecrets::default())
                .await
                .unwrap();
            let bak_rows = bak_drv
                .execute_read("main", "SELECT id, label FROM items ORDER BY id", None)
                .await
                .unwrap();
            bak_drv.close().await.unwrap();
            assert_eq!(
                bak_rows.rows,
                vec![
                    vec![Value::Int(1), Value::Text("baseline".into())],
                    vec![Value::Int(2), Value::Text("uncheckpointed-wal".into())],
                ]
            );
        }

        // 4. Error-path cleanup: invalid magic or corrupt live DB + WAL fallback must not leak `.tmp`
        // files, and corrupt live DB restore must preserve `<bak>.wal`.
        let _ = manager.disconnect(&cfg.id).await;
        std::fs::write(&db_path, b"corrupt-live-db-bytes").unwrap();
        std::fs::write(&wal_path, b"corrupt-live-wal-bytes").unwrap();
        let corrupt_restore_sum = run_duckdb_restore(
            &cfg,
            &manager,
            &backup_path,
            RestoreFormat::DuckDbFile,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap();
        let corrupt_bak = corrupt_restore_sum
            .pre_restore_backup
            .expect("expected pre-restore snapshot for corrupt live DB");
        let corrupt_bak_wal = duckdb_wal_path(&corrupt_bak);
        assert_eq!(std::fs::read(&corrupt_bak).unwrap(), b"corrupt-live-db-bytes");
        assert_eq!(
            std::fs::read(&corrupt_bak_wal).unwrap(),
            b"corrupt-live-wal-bytes",
            "expected raw .wal sidecar to be preserved alongside .bak when checkpoint fails"
        );

        // Invalid restore input leaves zero `.tmp` files behind.
        let bad_input = dir.path().join("bad_magic.duckdb");
        std::fs::write(&bad_input, b"NOT A VALID DUCKDB HEADER").unwrap();
        let bad_err = run_duckdb_restore(
            &cfg,
            &manager,
            &bad_input,
            RestoreFormat::DuckDbFile,
            &BackupProgress::new(),
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(bad_err, BackupError::UnsupportedFormat(_)));

        let leftover_tmps: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "found leaked .tmp files: {leftover_tmps:?}"
        );

        // Directly verify `verify_staged_duckdb_magic` removes `&tmp` on both `Ok(false)` and `Err`.
        let bad_tmp = dir.path().join("staged_bad.tmp");
        std::fs::write(&bad_tmp, b"NOT_DUCK").unwrap();
        let bad_magic_err = verify_staged_duckdb_magic(&bad_tmp, "bad magic").unwrap_err();
        assert!(matches!(bad_magic_err, BackupError::UnsupportedFormat(_)));
        assert!(!bad_tmp.exists(), "expected staged bad temp file to be deleted");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let unreadable_tmp = dir.path().join("staged_unreadable.tmp");
            std::fs::write(&unreadable_tmp, b"DUCKDATA").unwrap();
            std::fs::set_permissions(&unreadable_tmp, std::fs::Permissions::from_mode(0o000))
                .unwrap();
            if std::fs::File::open(&unreadable_tmp).is_err() {
                let io_err = verify_staged_duckdb_magic(&unreadable_tmp, "bad magic").unwrap_err();
                assert!(matches!(io_err, BackupError::Io(_)), "{io_err:?}");
                assert!(
                    !unreadable_tmp.exists(),
                    "expected staged unreadable temp file to be deleted on magic-check error"
                );
            } else {
                let _ = std::fs::set_permissions(
                    &unreadable_tmp,
                    std::fs::Permissions::from_mode(0o600),
                );
                let _ = std::fs::remove_file(&unreadable_tmp);
            }
        }
    }
}
