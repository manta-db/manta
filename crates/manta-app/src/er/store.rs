//! Persisted ER diagram node positions and view preferences (`<config_dir>/manta/er_layouts.json`).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::er::model::DetailLevel;

/// Current on-disk schema version for `er_layouts.json`.
pub const ER_LAYOUTS_VERSION: u32 = 1;

fn default_version() -> u32 {
    ER_LAYOUTS_VERSION
}

fn default_true() -> bool {
    true
}

mod detail_level_serde {
    use super::DetailLevel;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(level: &DetailLevel, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let s = match level {
            DetailLevel::AllColumns => "all_columns",
            DetailLevel::KeysOnly => "keys_only",
        };
        serializer.serialize_str(s)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<DetailLevel, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        match s.as_str() {
            "all_columns" => Ok(DetailLevel::AllColumns),
            "keys_only" => Ok(DetailLevel::KeysOnly),
            _ => Ok(DetailLevel::AllColumns),
        }
    }
}

/// Per-schema saved card positions and display toggles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErLayoutPrefs {
    #[serde(default)]
    pub positions: HashMap<String, [f32; 2]>,
    #[serde(default, with = "detail_level_serde")]
    pub detail_level: DetailLevel,
    #[serde(default = "default_true")]
    pub show_isolated: bool,
    #[serde(default = "default_true")]
    pub cluster_colors: bool,
}

impl Default for ErLayoutPrefs {
    fn default() -> Self {
        Self {
            positions: HashMap::new(),
            detail_level: DetailLevel::AllColumns,
            show_isolated: true,
            cluster_colors: true,
        }
    }
}

/// Root document stored in `er_layouts.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErLayoutStore {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub layouts: HashMap<String, ErLayoutPrefs>,
}

impl Default for ErLayoutStore {
    fn default() -> Self {
        Self {
            version: ER_LAYOUTS_VERSION,
            layouts: HashMap::new(),
        }
    }
}

impl ErLayoutStore {
    /// Reads the store at `path`. A missing or corrupt file falls back to an empty v1 store.
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(mut store) = serde_json::from_str::<Self>(&text) else {
            return Self::default();
        };
        if store.version == 0 {
            store.version = ER_LAYOUTS_VERSION;
        }
        store
    }

    /// Atomic write: temp file in the same directory with `0600` mode, `sync_all`, then rename.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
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
        std::fs::rename(&tmp, path)
    }
}

/// Canonical lookup key for an ER diagram within `(connection_id, database, schema)`.
pub fn er_layout_key(connection_id: &str, database: &str, schema: Option<&str>) -> String {
    format!("{connection_id}::{database}::{}", schema.unwrap_or(""))
}

/// Default location of the ER layouts file (`<config_dir>/manta/er_layouts.json`).
pub fn default_er_layouts_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join("er_layouts.json"))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Thread-safe handle to [`ErLayoutStore`] that persists mutations atomically to disk.
#[derive(Debug, Clone)]
pub struct ErLayoutHandle {
    store: Arc<Mutex<ErLayoutStore>>,
    write_lock: Arc<Mutex<()>>,
    path: Option<PathBuf>,
}

impl ErLayoutHandle {
    /// Loads existing layouts from `path`, falling back to an empty store on missing/corrupt input.
    pub fn load(path: Option<PathBuf>) -> Self {
        let store = path.as_deref().map(ErLayoutStore::load).unwrap_or_default();
        Self {
            store: Arc::new(Mutex::new(store)),
            write_lock: Arc::default(),
            path,
        }
    }

    /// Returns a snapshot of the full store.
    pub fn store(&self) -> ErLayoutStore {
        lock(&self.store).clone()
    }

    /// Returns the preferences for `key`, or empty defaults if none are stored.
    pub fn get(&self, key: &str) -> ErLayoutPrefs {
        lock(&self.store)
            .layouts
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    /// Mutates the preferences for `key` and atomically persists the updated store.
    pub fn update(&self, key: &str, change: impl FnOnce(&mut ErLayoutPrefs)) {
        {
            let mut store = lock(&self.store);
            let entry = store.layouts.entry(key.to_string()).or_default();
            change(entry);
        }
        self.persist();
    }

    /// Removes all entries belonging to `connection_id` and persists if any were removed.
    pub fn prune_connection(&self, connection_id: &str) {
        let prefix = format!("{connection_id}::");
        let changed = {
            let mut store = lock(&self.store);
            let before = store.layouts.len();
            store.layouts.retain(|k, _| !k.starts_with(&prefix));
            store.layouts.len() != before
        };
        if changed {
            self.persist();
        }
    }

    fn persist(&self) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        let _writing = lock(&self.write_lock);
        let snapshot = lock(&self.store).clone();
        if let Err(err) = snapshot.save(path) {
            log::warn!("failed to save {}: {err}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_save_load_roundtrip_and_corrupt_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("er_layouts.json");

        let k_pg_pub = er_layout_key("conn-1", "app", Some("public"));
        let k_pg_audit = er_layout_key("conn-1", "app", Some("audit"));
        let k_mysql = er_layout_key("conn-1", "shop", None);
        assert_ne!(k_pg_pub, k_pg_audit);
        assert_ne!(k_pg_pub, k_mysql);
        assert_eq!(k_pg_pub, "conn-1::app::public");
        assert_eq!(k_mysql, "conn-1::shop::");

        let handle = ErLayoutHandle::load(Some(path.clone()));
        handle.update(&k_pg_pub, |prefs| {
            prefs.positions.insert("public.users".into(), [40.0, 80.0]);
            prefs.detail_level = DetailLevel::KeysOnly;
            prefs.show_isolated = false;
            prefs.cluster_colors = false;
        });

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let reloaded = ErLayoutHandle::load(Some(path.clone()));
        let got = reloaded.get(&k_pg_pub);
        assert_eq!(got.positions.get("public.users"), Some(&[40.0, 80.0]));
        assert_eq!(got.detail_level, DetailLevel::KeysOnly);
        assert!(!got.show_isolated);
        assert!(!got.cluster_colors);
        assert_eq!(reloaded.get(&k_pg_audit), ErLayoutPrefs::default());

        let corrupt_path = dir.path().join("corrupt.json");
        std::fs::write(&corrupt_path, "{ broken json !!!").unwrap();
        let corrupt = ErLayoutStore::load(&corrupt_path);
        assert_eq!(corrupt.version, ER_LAYOUTS_VERSION);
        assert!(corrupt.layouts.is_empty());
    }

    #[test]
    fn prune_connection_removes_only_matching_connection_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("er_layouts.json");

        let k_a_pub = er_layout_key("conn-a", "app", Some("public"));
        let k_a_audit = er_layout_key("conn-a", "app", Some("audit"));
        let k_a_extra = er_layout_key("conn-a-extra", "app", Some("public"));
        let k_b_pub = er_layout_key("conn-b", "app", Some("public"));

        let handle = ErLayoutHandle::load(Some(path.clone()));
        for key in [&k_a_pub, &k_a_audit, &k_a_extra, &k_b_pub] {
            handle.update(key, |prefs| {
                prefs.positions.insert("t".into(), [10.0, 20.0]);
            });
        }

        handle.prune_connection("conn-a");

        let reloaded = ErLayoutHandle::load(Some(path));
        let store = reloaded.store();
        assert!(!store.layouts.contains_key(&k_a_pub));
        assert!(!store.layouts.contains_key(&k_a_audit));
        assert!(store.layouts.contains_key(&k_a_extra));
        assert!(store.layouts.contains_key(&k_b_pub));
    }
}
