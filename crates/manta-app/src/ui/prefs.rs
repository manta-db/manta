//! Persisted UI preferences (`<config_dir>/manta/ui.json`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::history::DEFAULT_SHARE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct UiPrefs {
    pub theme: ThemePref,
    pub connections_collapsed: bool,
    pub worktree_collapsed: bool,
    /// A Query tab opens with its History drawer shown.
    pub history_open: bool,
    /// The History drawer's share of the editor + drawer height (0..1, exclusive).
    pub history_share: f32,
    /// Runs are not recorded in the history.
    pub history_paused: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            theme: ThemePref::default(),
            connections_collapsed: false,
            worktree_collapsed: false,
            history_open: false,
            history_share: DEFAULT_SHARE,
            history_paused: false,
        }
    }
}

pub fn default_ui_prefs_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join("ui.json"))
}

impl UiPrefs {
    /// Collapses or reopens the Connections column.
    pub fn toggle_connections(&mut self) {
        self.connections_collapsed = !self.connections_collapsed;
    }

    /// Collapses or reopens the worktree (database tree) column.
    pub fn toggle_worktree(&mut self) {
        self.worktree_collapsed = !self.worktree_collapsed;
    }

    /// Never fails: unreadable/invalid input yields defaults, and each field
    /// falls back individually.
    pub fn load(path: &Path) -> UiPrefs {
        let mut prefs = UiPrefs::default();
        let Ok(text) = std::fs::read_to_string(path) else {
            return prefs;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            return prefs;
        };
        if let Some(t) = value
            .get("theme")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
        {
            prefs.theme = t;
        }
        if let Some(b) = value.get("connections_collapsed").and_then(|v| v.as_bool()) {
            prefs.connections_collapsed = b;
        }
        if let Some(b) = value.get("worktree_collapsed").and_then(|v| v.as_bool()) {
            prefs.worktree_collapsed = b;
        }
        if let Some(b) = value.get("history_open").and_then(|v| v.as_bool()) {
            prefs.history_open = b;
        }
        if let Some(share) = value
            .get("history_share")
            .and_then(|v| v.as_f64())
            .filter(|share| *share > 0. && *share < 1.)
        {
            prefs.history_share = share as f32;
        }
        if let Some(b) = value.get("history_paused").and_then(|v| v.as_bool()) {
            prefs.history_paused = b;
        }
        prefs
    }

    /// Atomic write: temp file in the same directory, then rename.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    }
}

/// The persisted prefs, shared by everything that changes them (theme switch, column
/// toggles). [`Self::update`] changes fields under a short lock from the UI thread;
/// [`Self::flush`] writes the latest state from a background thread. Writes are serialized by
/// a separate lock that `update` never takes, so a slow disk never blocks the UI, two writes
/// never share the temp file, and the last change always lands last.
#[derive(Debug, Clone, Default)]
pub struct PrefsWriter {
    state: Arc<Mutex<Pending>>,
    write: Arc<Mutex<()>>,
}

#[derive(Debug, Default)]
struct Pending {
    prefs: UiPrefs,
    dirty: bool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl PrefsWriter {
    /// Starts from the prefs on disk (nothing to write yet).
    pub fn new(prefs: UiPrefs) -> Self {
        Self {
            state: Arc::new(Mutex::new(Pending {
                prefs,
                dirty: false,
            })),
            write: Arc::default(),
        }
    }

    /// Changes some fields; the next flush writes them.
    pub fn update(&self, change: impl FnOnce(&mut UiPrefs)) {
        let mut state = lock(&self.state);
        change(&mut state.prefs);
        state.dirty = true;
    }

    /// Writes the latest prefs if anything changed since the last write. A failed write is
    /// ignored (the prefs are a convenience; the next change tries again).
    pub fn flush(&self, path: &Path) {
        self.flush_with(|prefs| {
            let _ = prefs.save(path);
        });
    }

    /// [`Self::flush`] with the write supplied by the caller.
    pub fn flush_with(&self, save: impl FnOnce(&UiPrefs)) {
        let _writing = lock(&self.write);
        // Taken while holding the write lock, so an older value can never be written after a
        // newer one; the state lock is released before the (slow) write.
        let latest = {
            let mut state = lock(&self.state);
            std::mem::take(&mut state.dirty).then_some(state.prefs)
        };
        if let Some(prefs) = latest {
            save(&prefs);
        }
    }
}
