//! `workspace.json`: persisted tabs/layouts, guarded by a per-file instance lock.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::state::SavedWorkspace;

/// Newest `workspace.json` version this build understands.
const WORKSPACE_VERSION: u32 = 1;

pub struct WorkspaceStore {
    path: PathBuf,
    _lock: std::fs::File,
    /// Cleared by [`Self::load`] when the file on disk can be neither read nor moved aside,
    /// so saving would overwrite tabs a later run could still restore.
    saving: AtomicBool,
    /// The number of the last [`Snapshot`] taken.
    taken: AtomicU64,
    /// The number and JSON of the snapshot last written; held across a write, so writes
    /// never overlap.
    written: Mutex<(u64, String)>,
}

/// Why [`WorkspaceStore::open`] gave no store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    /// Another instance holds the lock.
    Locked,
    /// The directory or lock file cannot be used (logged).
    Unavailable,
}

/// A serialized workspace, numbered in the order snapshots were taken.
pub struct Snapshot {
    seq: u64,
    json: String,
}

impl WorkspaceStore {
    pub fn open(path: PathBuf) -> Result<Self, OpenError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .inspect_err(|e| log::warn!("cannot create {}: {e}", dir.display()))
                .map_err(|_| OpenError::Unavailable)?;
        }
        let mut lock_name = path.as_os_str().to_owned();
        lock_name.push(".lock");
        let lock_path = PathBuf::from(lock_name);
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .inspect_err(|e| log::warn!("cannot open {}: {e}", lock_path.display()))
            .map_err(|_| OpenError::Unavailable)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                log::info!(
                    "{} is locked: another instance holds it; tabs will not be saved",
                    path.display()
                );
                return Err(OpenError::Locked);
            }
            Err(std::fs::TryLockError::Error(e)) => {
                log::warn!(
                    "cannot lock {}: {e}; tabs will not be saved",
                    path.display()
                );
                return Err(OpenError::Unavailable);
            }
        }
        Ok(Self {
            path,
            _lock: lock,
            saving: AtomicBool::new(true),
            taken: AtomicU64::new(0),
            written: Mutex::new((0, String::new())),
        })
    }

    /// Missing file -> empty. Unparsable or newer-version file -> renamed to
    /// `workspace.json.bad`, logged, `None`. Other read errors, or a failed move -> logged,
    /// `None`, file kept, and saving is off for this run.
    pub fn load(&self) -> Option<SavedWorkspace> {
        let text = match std::fs::read(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Some(SavedWorkspace::default());
            }
            Err(e) => {
                log::warn!(
                    "cannot read {}: {e}; tabs will not be saved this run",
                    self.path.display()
                );
                self.saving.store(false, Ordering::Relaxed);
                return None;
            }
        };
        match serde_json::from_slice::<SavedWorkspace>(&text) {
            Ok(w) if w.version <= WORKSPACE_VERSION => Some(w),
            parsed => {
                let why = match parsed {
                    Ok(w) => format!("newer version {}", w.version),
                    Err(e) => e.to_string(),
                };
                let bad = self.path.with_extension("json.bad");
                log::warn!(
                    "{} unusable ({why}); moving to {}",
                    self.path.display(),
                    bad.display()
                );
                if let Err(e) = std::fs::rename(&self.path, &bad) {
                    log::warn!(
                        "cannot move {}: {e}; tabs will not be saved this run",
                        self.path.display()
                    );
                    self.saving.store(false, Ordering::Relaxed);
                }
                None
            }
        }
    }

    /// Serializes `saved` (cheap, for the UI thread); [`Self::write`] writes it.
    pub fn snapshot(&self, saved: &SavedWorkspace) -> std::io::Result<Snapshot> {
        Ok(Snapshot {
            json: serde_json::to_string_pretty(saved).map_err(std::io::Error::other)?,
            seq: self.taken.fetch_add(1, Ordering::Relaxed) + 1,
        })
    }

    /// Writes `snap` unless it is what was last written or older than it, so unchanged
    /// ticks skip the disk and a late write never replaces newer data. A failed write moves
    /// nothing on, so the next one retries. Writes wait for each other.
    pub fn write(&self, snap: &Snapshot) -> std::io::Result<()> {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        if snap.seq < written.0 {
            return Ok(());
        }
        if snap.json == written.1 {
            written.0 = snap.seq;
            return Ok(());
        }
        self.write_json(&snap.json)?;
        *written = (snap.seq, snap.json.clone());
        Ok(())
    }

    /// Snapshots and writes `saved`.
    pub fn save(&self, saved: &SavedWorkspace) -> std::io::Result<()> {
        self.write(&self.snapshot(saved)?)
    }

    /// Atomic write: temp file in the same directory, then rename. Does nothing when
    /// [`Self::load`] turned saving off.
    fn write_json(&self, json: &str) -> std::io::Result<()> {
        if !self.saving.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut f = options.open(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &self.path)
    }
}

/// Default location (`<config_dir>/manta/workspace.json`).
pub fn default_workspace_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join("workspace.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("workspace.json")
    }

    #[test]
    fn second_open_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let a = WorkspaceStore::open(path(&dir)).expect("first open");
        assert_eq!(
            WorkspaceStore::open(path(&dir)).err(),
            Some(OpenError::Locked)
        );
        drop(a);
        assert!(WorkspaceStore::open(path(&dir)).is_ok());
    }

    #[test]
    fn missing_file_loads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let s = WorkspaceStore::open(path(&dir)).unwrap();
        assert_eq!(s.load(), Some(SavedWorkspace::default()));
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let s = WorkspaceStore::open(dir.path().join("sub").join("workspace.json")).unwrap();
        let mut w = SavedWorkspace::default();
        w.last_database_for_connection
            .insert("c".into(), "db".into());
        s.save(&w).unwrap();
        assert_eq!(s.load(), Some(w));
    }

    fn with_db(db: &str) -> SavedWorkspace {
        let mut w = SavedWorkspace::default();
        w.last_database_for_connection.insert("c".into(), db.into());
        w
    }

    #[test]
    fn write_skips_unchanged_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        let s = WorkspaceStore::open(p.clone()).unwrap();
        let w = SavedWorkspace::default();
        s.write(&s.snapshot(&w).unwrap()).unwrap();
        assert_eq!(s.load(), Some(w.clone()));
        std::fs::remove_file(&p).unwrap();
        s.write(&s.snapshot(&w).unwrap()).unwrap();
        assert!(!p.exists(), "unchanged workspace must not be written");
        s.write(&s.snapshot(&with_db("db")).unwrap()).unwrap();
        assert_eq!(s.load(), Some(with_db("db")));
    }

    #[test]
    fn write_retries_after_failure() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        let s = WorkspaceStore::open(p.clone()).unwrap();
        // A directory where the temp file goes makes the write fail.
        let tmp = dir.path().join("workspace.json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let w = SavedWorkspace::default();
        assert!(s.write(&s.snapshot(&w).unwrap()).is_err());
        std::fs::remove_dir(&tmp).unwrap();
        s.write(&s.snapshot(&w).unwrap()).unwrap();
        assert_eq!(s.load(), Some(w));
    }

    #[test]
    fn older_snapshot_never_replaces_newer() {
        let dir = tempfile::tempdir().unwrap();
        let s = WorkspaceStore::open(path(&dir)).unwrap();
        let old = s.snapshot(&with_db("old")).unwrap();
        let new = s.snapshot(&with_db("new")).unwrap();
        s.write(&new).unwrap();
        s.write(&old).unwrap();
        assert_eq!(s.load(), Some(with_db("new")));
    }

    #[test]
    fn older_snapshot_never_replaces_newer_unchanged_one() {
        let dir = tempfile::tempdir().unwrap();
        let s = WorkspaceStore::open(path(&dir)).unwrap();
        s.save(&with_db("a")).unwrap();
        let old = s.snapshot(&with_db("b")).unwrap();
        // Newer but equal to the file: nothing to write, yet `old` is now stale.
        s.save(&with_db("a")).unwrap();
        s.write(&old).unwrap();
        assert_eq!(s.load(), Some(with_db("a")));
    }

    #[test]
    fn corrupt_file_moves_to_bad() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        std::fs::write(&p, "{").unwrap();
        let s = WorkspaceStore::open(p.clone()).unwrap();
        assert_eq!(s.load(), None);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("workspace.json.bad")).unwrap(),
            "{"
        );
        assert!(!p.exists());
    }

    #[test]
    fn future_version_moves_to_bad() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        let text = r#"{"version":2,"last_database_for_connection":{},"worktrees":[]}"#;
        std::fs::write(&p, text).unwrap();
        let s = WorkspaceStore::open(p.clone()).unwrap();
        assert_eq!(s.load(), None);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("workspace.json.bad")).unwrap(),
            text
        );
        assert!(!p.exists());
    }

    #[test]
    fn non_utf8_file_moves_to_bad() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        let bytes = [0xff, 0xfe, 0x00];
        std::fs::write(&p, bytes).unwrap();
        let s = WorkspaceStore::open(p.clone()).unwrap();
        assert_eq!(s.load(), None);
        assert_eq!(
            std::fs::read(dir.path().join("workspace.json.bad")).unwrap(),
            bytes
        );
        assert!(!p.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_file_disables_saving() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        std::fs::write(&p, "{}").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&p).is_ok() {
            return; // Root reads any file.
        }
        let s = WorkspaceStore::open(p.clone()).unwrap();
        assert_eq!(s.load(), None);
        s.save(&with_db("db")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{}");
    }

    #[test]
    fn failed_move_to_bad_disables_saving() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        std::fs::write(&p, "{").unwrap();
        // A non-empty directory where the `.bad` file goes makes the rename fail.
        let bad = dir.path().join("workspace.json.bad");
        std::fs::create_dir(&bad).unwrap();
        std::fs::write(bad.join("x"), "").unwrap();
        let s = WorkspaceStore::open(p.clone()).unwrap();
        assert_eq!(s.load(), None);
        s.save(&with_db("db")).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{");
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        let s = WorkspaceStore::open(p.clone()).unwrap();
        s.save(&SavedWorkspace::default()).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
