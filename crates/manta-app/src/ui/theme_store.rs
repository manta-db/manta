//! Atomic JSON persistence for user custom and imported themes under
//! `<config_dir>/manta/themes/`. Kept GPUI-free for direct unit testing.

use crate::trf;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::ui::theme_catalog::{ThemeDefinition, built_in_themes};

const FALLBACK_SLUG: &str = "custom-theme";

/// Returns `<config_dir>/manta/themes` when a user config directory is available.
pub fn default_themes_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join("themes"))
}

fn validate_theme_id(id: &str) -> std::io::Result<()> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains("..")
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid theme id: {id:?}"),
        ));
    }
    Ok(())
}

fn is_built_in_id(id: &str) -> bool {
    built_in_themes()
        .iter()
        .any(|t| t.id.eq_ignore_ascii_case(id))
}

fn is_id_taken(candidate: &str, existing_ids: &[String]) -> bool {
    is_built_in_id(candidate)
        || existing_ids
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(candidate))
}

fn kebab_slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        FALLBACK_SLUG.to_string()
    } else {
        slug
    }
}

fn disambiguate_slug(base: &str, existing_ids: &[String]) -> String {
    if !is_id_taken(base, existing_ids) {
        return base.to_string();
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !is_id_taken(&candidate, existing_ids) {
            return candidate;
        }
        suffix += 1;
    }
}

/// Converts a display name into a kebab-case slug ID that avoids collisions with
/// built-in theme IDs and `existing_ids`, appending `-2`, `-3`, ... as needed.
pub fn slugify_theme_id(name: &str, existing_ids: &[String]) -> String {
    let base = kebab_slug(name);
    disambiguate_slug(&base, existing_ids)
}

/// Loads all valid custom `.json` theme definitions from `dir`, skipping unreadable
/// or corrupt files with `log::warn` and suffixing `-custom` on built-in ID collisions.
pub fn load_custom_themes(dir: &Path) -> Vec<ThemeDefinition> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => {
            log::warn!("Failed to read custom themes directory {dir:?}: {err}");
            return Vec::new();
        }
    };

    let mut json_paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .collect();
    json_paths.sort();

    let mut themes = Vec::new();
    let mut seen_ids = Vec::new();

    for path in json_paths {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                log::warn!("Skipping unreadable custom theme {path:?}: {err}");
                continue;
            }
        };
        let mut theme: ThemeDefinition = match serde_json::from_str(&text) {
            Ok(theme) => theme,
            Err(err) => {
                log::warn!("Skipping corrupt custom theme {path:?}: {err}");
                continue;
            }
        };

        theme.built_in = false;
        if theme.id.trim().is_empty() || validate_theme_id(&theme.id).is_err() {
            let fallback_source = if theme.name.trim().is_empty() {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(FALLBACK_SLUG)
            } else {
                theme.name.as_str()
            };
            theme.id = slugify_theme_id(fallback_source, &seen_ids);
        } else if is_built_in_id(&theme.id) {
            let custom_base = format!("{}-custom", theme.id);
            theme.id = disambiguate_slug(&custom_base, &seen_ids);
        } else if seen_ids
            .iter()
            .any(|seen| seen.eq_ignore_ascii_case(&theme.id))
        {
            theme.id = disambiguate_slug(&theme.id, &seen_ids);
        }

        seen_ids.push(theme.id.clone());
        themes.push(theme);
    }

    themes.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    themes
}

/// Atomically writes `theme` as `<id>.json` inside `dir` via `<id>.json.tmp` ->
/// `sync_all` -> `rename`, forcing `built_in = false`.
pub fn save_custom_theme(dir: &Path, theme: &ThemeDefinition) -> std::io::Result<PathBuf> {
    validate_theme_id(&theme.id)?;
    std::fs::create_dir_all(dir)?;

    let mut stored = theme.clone();
    stored.built_in = false;

    let dest = dir.join(format!("{}.json", stored.id));
    let tmp = dir.join(format!("{}.json.tmp", stored.id));
    let json = serde_json::to_string_pretty(&stored).map_err(std::io::Error::other)?;

    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &dest)
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_result.map(|()| dest)
}

/// Deletes `<id>.json` from `dir`, treating missing files as already deleted.
pub fn delete_custom_theme(dir: &Path, id: &str) -> std::io::Result<()> {
    validate_theme_id(id)?;
    let path = dir.join(format!("{id}.json"));
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Serializes `theme` as pretty JSON suitable for export and round-trip re-import.
pub fn export_theme_json(theme: &ThemeDefinition) -> Result<String, String> {
    serde_json::to_string_pretty(theme)
        .map_err(|err| trf!("Failed to serialize theme '{theme}': {err}", theme = theme.name, err = err))
}

#[cfg(test)]
mod tests {
    use manta_terminal::colors::TERMINAL_DARK;

    use crate::ui::theme_catalog::{
        CoreThemeColors, ThemeDefinition, ThemeKind, ThemeOverrides, built_in_themes,
        find_built_in,
    };

    use super::*;

    fn sample_custom_theme(id: &str, name: &str) -> ThemeDefinition {
        ThemeDefinition {
            id: id.to_string(),
            name: name.to_string(),
            kind: ThemeKind::Dark,
            built_in: false,
            core: CoreThemeColors {
                bg: 0x161618,
                sidebar: 0x1d1d20,
                panel: 0x202023,
                border: 0x2e2e33,
                text: 0xe6e6e8,
                muted: 0x939399,
                accent: 0xd97757,
                success: 0x22c55e,
                warning: 0xf2b44a,
                danger: 0xf87171,
                sql_keyword: 0x60a5fa,
                sql_string: 0x4ade80,
            },
            overrides: ThemeOverrides {
                sql_comment: Some(0x71717a),
                terminal_ansi: Some(TERMINAL_DARK.ansi),
                ..ThemeOverrides::default()
            },
        }
    }

    #[test]
    fn save_load_delete_custom_theme_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut theme = sample_custom_theme("my-custom-theme", "My Custom Theme");
        // Even if caller forgot to clear `built_in`, store enforces `built_in == false`.
        theme.built_in = true;

        let saved_path = save_custom_theme(dir.path(), &theme).unwrap();
        assert_eq!(saved_path, dir.path().join("my-custom-theme.json"));
        assert!(saved_path.exists());
        assert!(!dir.path().join("my-custom-theme.json.tmp").exists());

        // Corrupt JSON and non-JSON sibling files must be skipped without failing valid themes.
        std::fs::write(dir.path().join("corrupt.json"), "{ not valid json").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "ignore me").unwrap();

        let loaded = load_custom_themes(dir.path());
        let mut expected = theme.clone();
        expected.built_in = false;
        assert_eq!(loaded, vec![expected]);
        assert!(!loaded[0].built_in);

        delete_custom_theme(dir.path(), &theme.id).unwrap();
        assert!(!saved_path.exists());

        std::fs::remove_file(dir.path().join("corrupt.json")).unwrap();
        assert!(load_custom_themes(dir.path()).is_empty());

        // Non-existent directory loads cleanly as empty.
        let missing = dir.path().join("non-existent-subdir");
        assert!(load_custom_themes(&missing).is_empty());
    }

    #[test]
    fn slugify_avoids_built_in_and_existing_collisions() {
        let manta_slug = slugify_theme_id("Manta Dark", &[]);
        assert_ne!(manta_slug, "manta-dark");
        assert_eq!(manta_slug, "manta-dark-2");
        assert_eq!(
            slugify_theme_id("Manta Dark", &[manta_slug]),
            "manta-dark-3"
        );

        assert_ne!(slugify_theme_id("Tokyo Night", &[]), "tokyo-night");
        assert_eq!(slugify_theme_id("Ocean Breeze", &[]), "ocean-breeze");
        assert_eq!(
            slugify_theme_id("Ocean Breeze", &["ocean-breeze".to_string()]),
            "ocean-breeze-2"
        );
        assert_eq!(
            slugify_theme_id(
                "Ocean Breeze",
                &["ocean-breeze".to_string(), "ocean-breeze-2".to_string()]
            ),
            "ocean-breeze-3"
        );
        assert_eq!(
            slugify_theme_id("  My Cool Theme!! (v2)  ", &[]),
            "my-cool-theme-v2"
        );
        assert_eq!(slugify_theme_id("???", &[]), "custom-theme");
    }

    #[test]
    fn load_custom_themes_suffixes_builtin_collision_and_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let mut collided = find_built_in("dracula").unwrap();
        collided.name = "My Dracula".to_string();
        std::fs::write(
            dir.path().join("a.json"),
            serde_json::to_string_pretty(&collided).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("b.json"),
            serde_json::to_string_pretty(&collided).unwrap(),
        )
        .unwrap();

        let loaded = load_custom_themes(dir.path());
        assert_eq!(loaded.len(), 2);
        let built_in_ids: Vec<String> = built_in_themes().into_iter().map(|t| t.id).collect();
        for t in &loaded {
            assert!(!t.built_in);
            assert!(!built_in_ids.contains(&t.id));
        }
        assert_eq!(loaded[0].id, "dracula-custom");
        assert_ne!(loaded[0].id, loaded[1].id);
    }

    #[test]
    fn save_delete_validate_ids_and_export_json_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        for bad_id in ["", ".", "..", "../escape", "sub/dir", "sub\\dir"] {
            let bad_theme = sample_custom_theme(bad_id, "Bad");
            assert!(save_custom_theme(dir.path(), &bad_theme).is_err());
            assert!(delete_custom_theme(dir.path(), bad_id).is_err());
        }

        // Deleting a missing file is idempotent.
        delete_custom_theme(dir.path(), "never-existed").unwrap();

        let theme = sample_custom_theme("export-test", "Export Test");
        let json = export_theme_json(&theme).unwrap();
        let decoded: ThemeDefinition = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, theme);

        if let Some(default_dir) = default_themes_dir() {
            assert!(default_dir.ends_with(Path::new("manta").join("themes")));
        }
    }
}
