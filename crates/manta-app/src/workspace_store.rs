//! `workspace.json`: persisted tabs/layouts, guarded by a per-file instance lock.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::state::SavedWorkspace;

/// Newest `workspace.json` version this build understands.
const WORKSPACE_VERSION: u32 = 1;

pub struct WorkspaceStore {
    path: PathBuf,
    _lock: std::fs::File,
    /// Cleared by [`Self::load`] when the file on disk can be neither read nor moved aside,
    /// so saving would overwrite tabs a later run could still restore.
    saving: AtomicBool,
}

impl WorkspaceStore {
    /// `None` when another instance holds the lock (or the lock file cannot be opened).
    pub fn open(path: PathBuf) -> Option<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .inspect_err(|e| log::warn!("cannot create {}: {e}", dir.display()))
                .ok()?;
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
            .ok()?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                log::info!(
                    "{} is locked: another instance holds it; tabs will not be saved",
                    path.display()
                );
                return None;
            }
            Err(std::fs::TryLockError::Error(e)) => {
                log::warn!(
                    "cannot lock {}: {e}; tabs will not be saved",
                    path.display()
                );
                return None;
            }
        }
        Some(Self {
            path,
            _lock: lock,
            saving: AtomicBool::new(true),
        })
    }

    /// Missing file -> empty. Unparsable or newer-version file -> renamed to
    /// `workspace.json.bad`, logged, empty. Other read errors, or a failed move -> logged,
    /// empty, file kept, and saving is off for this run.
    pub fn load(&self) -> SavedWorkspace {
        let text = match std::fs::read(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return SavedWorkspace::default();
            }
            Err(e) => {
                log::warn!(
                    "cannot read {}: {e}; tabs will not be saved this run",
                    self.path.display()
                );
                self.saving.store(false, Ordering::Relaxed);
                return SavedWorkspace::default();
            }
        };
        match serde_json::from_slice::<SavedWorkspace>(&text) {
            Ok(w) if w.version <= WORKSPACE_VERSION => w,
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
                SavedWorkspace::default()
            }
        }
    }

    /// Atomic write: temp file in the same directory, then rename. Does nothing when
    /// [`Self::load`] turned saving off.
    pub fn save(&self, saved: &SavedWorkspace) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(saved).map_err(std::io::Error::other)?;
        self.write(&json)
    }

    /// Like [`Self::save`], but only when the JSON differs from `last` (the last JSON
    /// written). `last` moves on only after a successful write, so a failed one is retried.
    pub fn save_if_changed(
        &self,
        saved: &SavedWorkspace,
        last: &mut String,
    ) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(saved).map_err(std::io::Error::other)?;
        if json == *last {
            return Ok(());
        }
        self.write(&json)?;
        *last = json;
        Ok(())
    }

    fn write(&self, json: &str) -> std::io::Result<()> {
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
        assert!(WorkspaceStore::open(path(&dir)).is_none());
        drop(a);
        assert!(WorkspaceStore::open(path(&dir)).is_some());
    }

    #[test]
    fn missing_file_loads_empty() {
        let dir = tempfile::tempdir().unwrap();
        let s = WorkspaceStore::open(path(&dir)).unwrap();
        assert_eq!(s.load(), SavedWorkspace::default());
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let s = WorkspaceStore::open(dir.path().join("sub").join("workspace.json")).unwrap();
        let mut w = SavedWorkspace::default();
        w.last_database_for_connection
            .insert("c".into(), "db".into());
        s.save(&w).unwrap();
        assert_eq!(s.load(), w);
    }

    #[test]
    fn save_if_changed_writes_only_changes() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        let s = WorkspaceStore::open(p.clone()).unwrap();
        let mut last = String::new();
        let mut w = SavedWorkspace::default();
        s.save_if_changed(&w, &mut last).unwrap();
        assert_eq!(s.load(), w);
        std::fs::remove_file(&p).unwrap();
        s.save_if_changed(&w, &mut last).unwrap();
        assert!(!p.exists(), "unchanged workspace must not be written");
        w.last_database_for_connection
            .insert("c".into(), "db".into());
        s.save_if_changed(&w, &mut last).unwrap();
        assert_eq!(s.load(), w);
    }

    #[test]
    fn save_if_changed_retries_after_failure() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        let s = WorkspaceStore::open(p.clone()).unwrap();
        // A directory where the temp file goes makes the write fail.
        let tmp = dir.path().join("workspace.json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let mut last = String::new();
        let w = SavedWorkspace::default();
        assert!(s.save_if_changed(&w, &mut last).is_err());
        assert_eq!(last, "");
        std::fs::remove_dir(&tmp).unwrap();
        s.save_if_changed(&w, &mut last).unwrap();
        assert_eq!(s.load(), w);
        assert_ne!(last, "");
    }

    #[test]
    fn corrupt_file_moves_to_bad() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        std::fs::write(&p, "{").unwrap();
        let s = WorkspaceStore::open(p.clone()).unwrap();
        assert_eq!(s.load(), SavedWorkspace::default());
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
        assert_eq!(s.load(), SavedWorkspace::default());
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
        assert_eq!(s.load(), SavedWorkspace::default());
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
        assert_eq!(s.load(), SavedWorkspace::default());
        s.save(&SavedWorkspace::default()).unwrap();
        s.save_if_changed(&SavedWorkspace::default(), &mut String::new())
            .unwrap();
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
        assert_eq!(s.load(), SavedWorkspace::default());
        s.save(&SavedWorkspace::default()).unwrap();
        s.save_if_changed(&SavedWorkspace::default(), &mut String::new())
            .unwrap();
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
