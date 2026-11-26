//! Persisted UI preferences (`<config_dir>/manta/ui.json`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct UiPrefs {
    pub theme: ThemePref,
    pub connections_collapsed: bool,
    pub worktree_collapsed: bool,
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

/// Hands prefs from the UI thread to a blocking thread: [`Self::queue`] keeps only the newest
/// value, [`Self::flush`] writes it. Writes are serialized, so quick successive changes never
/// share the temp file and the last change always lands last.
#[derive(Debug, Clone, Default)]
pub struct PrefsWriter {
    latest: Arc<Mutex<Option<UiPrefs>>>,
}

impl PrefsWriter {
    pub fn queue(&self, prefs: UiPrefs) {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(prefs);
    }

    /// Writes the newest queued prefs, if any. A failed write is ignored (the prefs are a
    /// convenience; the next change tries again).
    pub fn flush(&self, path: &Path) {
        let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prefs) = latest.take() {
            let _ = prefs.save(path);
        }
    }
}
