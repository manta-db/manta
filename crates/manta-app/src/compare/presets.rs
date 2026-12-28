//! Persisted named Compare & Sync presets (`<config_dir>/manta/compare_presets.json`).

use crate::trf;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::compare::CompareMode;

/// Persisted connection/database/schema selection for one side of a compare preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetEndpoint {
    pub connection_id: String,
    pub database: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
}

/// Named Compare & Sync configuration that can be saved and reloaded in one click.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparePreset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub mode: CompareMode,
    pub source: PresetEndpoint,
    pub target: PresetEndpoint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_table: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_columns: Vec<String>,
}

/// Disk persistence helpers for [`ComparePreset`] lists.
pub struct ComparePresetStore;

impl ComparePresetStore {
    /// Default location: `<config_dir>/manta/compare_presets.json`.
    pub fn default_path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("manta").join("compare_presets.json"))
    }

    /// Loads presets from `path`, falling back to an empty list when missing or corrupt.
    pub fn load_from(path: &Path) -> Vec<ComparePreset> {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Vec::new();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Atomically persists `presets` to `path` via temp file + rename.
    pub fn save_to(path: &Path, presets: &[ComparePreset]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| trf!("failed to create preset directory: {err}", err = e))?;
        }
        let json = serde_json::to_string_pretty(presets)
            .map_err(|e| trf!("failed to serialize compare presets: {err}", err = e))?;
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options
            .open(&tmp)
            .map_err(|e| trf!("failed to open temp preset file: {err}", err = e))?;
        f.write_all(json.as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                trf!("failed to write compare presets: {err}", err = e)
            })?;
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            trf!("failed to replace compare presets file: {err}", err = e)
        })
    }

    /// Inserts or updates a preset by matching `id`, or by case-insensitive trimmed `name`.
    pub fn upsert(presets: &mut Vec<ComparePreset>, mut preset: ComparePreset) {
        preset.name = preset.name.trim().to_string();
        if let Some(existing) = presets
            .iter_mut()
            .find(|p| p.id == preset.id || p.name.eq_ignore_ascii_case(&preset.name))
        {
            preset.id = existing.id.clone();
            *existing = preset;
        } else {
            presets.push(preset);
        }
    }

    /// Removes the preset with `id`. Returns `true` if one was removed.
    pub fn delete(presets: &mut Vec<ComparePreset>, id: &str) -> bool {
        let before = presets.len();
        presets.retain(|p| p.id != id);
        presets.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_preset(id: &str, name: &str) -> ComparePreset {
        ComparePreset {
            id: id.into(),
            name: name.into(),
            mode: CompareMode::Schema,
            source: PresetEndpoint {
                connection_id: "src-1".into(),
                database: "app_db".into(),
                schema: Some("public".into()),
            },
            target: PresetEndpoint {
                connection_id: "tgt-1".into(),
                database: "app_db".into(),
                schema: Some("public".into()),
            },
            row_table: Some("users".into()),
            key_columns: vec!["id".into()],
        }
    }

    #[test]
    fn preset_store_round_trip_and_atomic_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("compare_presets.json");
        let list = vec![sample_preset("p1", "Staging -> Prod")];
        ComparePresetStore::save_to(&path, &list).unwrap();
        assert_eq!(ComparePresetStore::load_from(&path), list);
        // No temp file left behind.
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn preset_store_missing_or_corrupt_file_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        assert!(ComparePresetStore::load_from(&missing).is_empty());

        let corrupt = dir.path().join("corrupt.json");
        std::fs::write(&corrupt, "{not valid json").unwrap();
        assert!(ComparePresetStore::load_from(&corrupt).is_empty());
    }

    #[test]
    fn preset_store_upsert_replaces_existing_id_or_matching_name_and_delete_removes() {
        let mut presets = vec![sample_preset("p1", "Staging -> Prod")];

        // Overwrite by case-insensitive name preserves original id.
        let mut updated = sample_preset("p-new", "  staging -> prod  ");
        updated.mode = CompareMode::Rows;
        ComparePresetStore::upsert(&mut presets, updated);
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].id, "p1");
        assert_eq!(presets[0].name, "staging -> prod");
        assert_eq!(presets[0].mode, CompareMode::Rows);

        // Add distinct preset.
        ComparePresetStore::upsert(&mut presets, sample_preset("p2", "Dev -> Staging"));
        assert_eq!(presets.len(), 2);

        // Delete by id.
        assert!(ComparePresetStore::delete(&mut presets, "p1"));
        assert!(!ComparePresetStore::delete(&mut presets, "p1"));
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].id, "p2");
    }
}
