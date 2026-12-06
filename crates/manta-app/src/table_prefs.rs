//! Persisted per-table preferences (`<config_dir>/manta/table_prefs.json`).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::grid_filter::{FilterRule, HighlightRule};

/// Current on-disk schema version for `table_prefs.json`.
pub const TABLE_PREFS_VERSION: u32 = 2;

fn default_version() -> u32 {
    TABLE_PREFS_VERSION
}

/// A named filter preset saved for a specific table or view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFilter {
    pub id: String,
    pub name: String,
    pub body: SavedFilterBody,
}

/// Payload of a [`SavedFilter`]: either structured visual rules or a raw SQL `WHERE` clause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedFilterBody {
    Visual { rules: Vec<FilterRule> },
    RawSql { sql: String },
}

/// Per-table column widths, pinned-left columns, hidden columns, and custom column order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ColumnLayoutPrefs {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub widths: HashMap<String, f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
}

/// Per-table saved filters, conditional highlight rules, and column layout.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TablePrefs {
    #[serde(default)]
    pub saved_filters: Vec<SavedFilter>,
    #[serde(default)]
    pub highlight_rules: Vec<HighlightRule>,
    #[serde(default)]
    pub columns: ColumnLayoutPrefs,
}

/// Root document stored in `table_prefs.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TablePrefsStore {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub tables: HashMap<String, TablePrefs>,
}

impl Default for TablePrefsStore {
    fn default() -> Self {
        Self {
            version: TABLE_PREFS_VERSION,
            tables: HashMap::new(),
        }
    }
}

impl TablePrefsStore {
    /// Reads the store at `path`. A missing or corrupt file falls back to an empty store.
    /// Older schema versions (v0/v1) are migrated in-place to [`TABLE_PREFS_VERSION`].
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(mut store) = serde_json::from_str::<Self>(&text) else {
            return Self::default();
        };
        if store.version < TABLE_PREFS_VERSION {
            store.version = TABLE_PREFS_VERSION;
        }
        store
    }

    /// Atomic write: temp file in the same directory, then rename.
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

/// Canonical lookup key for a table/object within a connection and database.
pub fn table_prefs_key(connection_id: &str, database: &str, object: &str) -> String {
    format!("{connection_id}::{database}::{object}")
}

/// Default location of the per-table preferences file (`<config_dir>/manta/table_prefs.json`).
pub fn default_table_prefs_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join("table_prefs.json"))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Thread-safe handle to [`TablePrefsStore`] that persists mutations atomically to disk.
#[derive(Debug, Clone)]
pub struct TablePrefsHandle {
    store: Arc<Mutex<TablePrefsStore>>,
    write_lock: Arc<Mutex<()>>,
    path: Option<PathBuf>,
}

impl TablePrefsHandle {
    /// Loads existing preferences from `path`, falling back to an empty store on missing/corrupt input.
    pub fn load(path: Option<PathBuf>) -> Self {
        let store = path
            .as_deref()
            .map(TablePrefsStore::load)
            .unwrap_or_default();
        Self {
            store: Arc::new(Mutex::new(store)),
            write_lock: Arc::default(),
            path,
        }
    }

    /// Returns a snapshot of the full store.
    pub fn store(&self) -> TablePrefsStore {
        lock(&self.store).clone()
    }

    /// Returns the preferences for `key`, or empty defaults if none are stored.
    pub fn get(&self, key: &str) -> TablePrefs {
        lock(&self.store)
            .tables
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    /// Mutates the preferences for `key` and atomically persists the updated store.
    pub fn update(&self, key: &str, change: impl FnOnce(&mut TablePrefs)) {
        {
            let mut store = lock(&self.store);
            let entry = store.tables.entry(key.to_string()).or_default();
            change(entry);
        }
        self.persist();
    }

    /// Removes all entries belonging to `connection_id` and persists if any were removed.
    pub fn prune_connection(&self, connection_id: &str) {
        let prefix = format!("{connection_id}::");
        let changed = {
            let mut store = lock(&self.store);
            let before = store.tables.len();
            store.tables.retain(|k, _| !k.starts_with(&prefix));
            store.tables.len() != before
        };
        if changed {
            self.persist();
        }
    }

    /// Clears `columns` across every table entry while preserving `saved_filters` and `highlight_rules`.
    pub fn reset_all_column_layouts(&self) {
        let changed = {
            let mut store = lock(&self.store);
            let mut changed = false;
            for entry in store.tables.values_mut() {
                if entry.columns != ColumnLayoutPrefs::default() {
                    entry.columns = ColumnLayoutPrefs::default();
                    changed = true;
                }
            }
            changed
        };
        if changed {
            self.persist();
        }
    }

    fn persist(&self) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        // Serialize disk writes so two concurrent mutations cannot share the temp file,
        // and snapshot under the write lock so an older state never overwrites a newer one.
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
    use crate::grid_filter::{
        FilterCombinator, FilterOp, FilterRule, HighlightColor, HighlightRule, HighlightScope,
    };

    #[test]
    fn round_trip_saved_filters_visual_and_raw_sql_plus_highlights() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("table_prefs.json");
        let key = table_prefs_key("conn-1", "app_db", "orders");
        assert_eq!(key, "conn-1::app_db::orders");

        let visual_rule = FilterRule {
            id: 1,
            enabled: true,
            combinator: FilterCombinator::And,
            column: "status".to_string(),
            op: FilterOp::Eq,
            value: "paid".to_string(),
            value_end: String::new(),
        };
        let visual_filter = SavedFilter {
            id: "f-visual".to_string(),
            name: "Paid orders".to_string(),
            body: SavedFilterBody::Visual {
                rules: vec![visual_rule],
            },
        };
        let raw_filter = SavedFilter {
            id: "f-raw".to_string(),
            name: "High value".to_string(),
            body: SavedFilterBody::RawSql {
                sql: "total_cents > 10000".to_string(),
            },
        };
        let highlight = HighlightRule {
            id: 42,
            enabled: true,
            column: "total_cents".to_string(),
            op: FilterOp::Gte,
            value: "50000".to_string(),
            value_end: String::new(),
            scope: HighlightScope::Row,
            color: HighlightColor::Amber,
        };

        let handle = TablePrefsHandle::load(Some(path.clone()));
        handle.update(&key, |prefs| {
            prefs.saved_filters.push(visual_filter.clone());
            prefs.saved_filters.push(raw_filter.clone());
            prefs.highlight_rules.push(highlight.clone());
        });

        let reloaded = TablePrefsHandle::load(Some(path.clone()));
        let got = reloaded.get(&key);
        assert_eq!(got.saved_filters, vec![visual_filter, raw_filter]);
        assert_eq!(got.highlight_rules, vec![highlight]);

        // Verify serde tagged enum format on disk.
        let raw_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw_json["version"], TABLE_PREFS_VERSION);
        assert_eq!(
            raw_json["tables"][&key]["saved_filters"][0]["body"]["kind"],
            "visual"
        );
        assert_eq!(
            raw_json["tables"][&key]["saved_filters"][1]["body"]["kind"],
            "raw_sql"
        );
    }

    #[test]
    fn missing_or_corrupt_file_falls_back_to_empty_store() {
        let dir = tempfile::tempdir().unwrap();
        let missing_path = dir.path().join("does_not_exist.json");
        let missing_store = TablePrefsStore::load(&missing_path);
        assert_eq!(missing_store.version, TABLE_PREFS_VERSION);
        assert!(missing_store.tables.is_empty());

        let corrupt_path = dir.path().join("corrupt.json");
        std::fs::write(&corrupt_path, "{ not valid json !!!").unwrap();
        let corrupt_store = TablePrefsStore::load(&corrupt_path);
        assert_eq!(corrupt_store.version, TABLE_PREFS_VERSION);
        assert!(corrupt_store.tables.is_empty());
    }

    #[test]
    fn prune_connection_removes_only_matching_connection_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("table_prefs.json");
        let handle = TablePrefsHandle::load(Some(path.clone()));

        let k_a1 = table_prefs_key("conn-a", "db1", "orders");
        let k_a2 = table_prefs_key("conn-a", "db2", "users");
        let k_b1 = table_prefs_key("conn-b", "db1", "orders");
        let k_prefix = table_prefs_key("conn-a-extra", "db1", "items");

        let make_filter = |id: &str| SavedFilter {
            id: id.to_string(),
            name: id.to_string(),
            body: SavedFilterBody::RawSql {
                sql: "1 = 1".to_string(),
            },
        };

        handle.update(&k_a1, |p| p.saved_filters.push(make_filter("a1")));
        handle.update(&k_a2, |p| p.saved_filters.push(make_filter("a2")));
        handle.update(&k_b1, |p| p.saved_filters.push(make_filter("b1")));
        handle.update(&k_prefix, |p| p.saved_filters.push(make_filter("extra")));

        handle.prune_connection("conn-a");

        let reloaded = TablePrefsHandle::load(Some(path));
        let store = reloaded.store();
        assert_eq!(store.tables.len(), 2);
        assert!(!store.tables.contains_key(&k_a1));
        assert!(!store.tables.contains_key(&k_a2));
        assert!(store.tables.contains_key(&k_b1));
        assert!(store.tables.contains_key(&k_prefix));
        assert_eq!(reloaded.get(&k_b1).saved_filters.len(), 1);
    }

    #[test]
    fn default_path_uses_manta_table_prefs_json() {
        if let Some(path) = default_table_prefs_path() {
            assert!(path.ends_with(Path::new("manta").join("table_prefs.json")));
        }
    }
}
