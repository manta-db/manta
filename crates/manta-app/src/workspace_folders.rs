//! Linked local SQL folders (2-way `.sql` files with Git status) and virtual sidebar
//! table folders persisted in `UiPrefs`.

use crate::i18n::tr;
use crate::trf;
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const MAX_SCAN_DEPTH: usize = 4;
const MAX_SQL_FILES: usize = 500;
const IGNORED_DIRS: &[&str] = &[".git", "node_modules", "target", ".next", "dist", "build"];

/// Git working-tree status of a linked `.sql` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitFileStatus {
    Modified,
    Added,
    Untracked,
    Deleted,
}

impl GitFileStatus {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Untracked => "?",
            Self::Deleted => "D",
        }
    }
}

/// One `.sql` file discovered inside a linked local folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedSqlFile {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub git_status: Option<GitFileStatus>,
}

/// Stable storage key for per-worktree folder settings in `UiPrefs`.
pub fn worktree_folder_key(connection_id: &str, database: &str) -> String {
    format!("{connection_id}::{database}")
}

/// Recursively scans `root` for `.sql` files (up to `MAX_SCAN_DEPTH` / `MAX_SQL_FILES`) and
/// annotates each file with its Git status when `root` is inside a Git working tree.
pub fn scan_linked_sql_folder(root: &Path) -> Result<Vec<LinkedSqlFile>, String> {
    if !root.is_dir() {
        return Err(trf!("Folder does not exist: {path}", path = root.display()));
    }
    let git_map = git_status_map(root);
    let mut files = Vec::new();
    collect_sql_files(root, root, 0, &git_map, &mut files);
    files.sort_by(|a, b| {
        a.rel_path
            .to_ascii_lowercase()
            .cmp(&b.rel_path.to_ascii_lowercase())
    });
    Ok(files)
}

fn collect_sql_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    git_map: &HashMap<String, GitFileStatus>,
    out: &mut Vec<LinkedSqlFile>,
) {
    if depth > MAX_SCAN_DEPTH || out.len() >= MAX_SQL_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();

    for path in children {
        if out.len() >= MAX_SQL_FILES {
            break;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if path.is_dir() {
            if IGNORED_DIRS.contains(&name) {
                continue;
            }
            collect_sql_files(root, &path, depth + 1, git_map, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
        {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let status = git_map.get(&rel).copied();
            out.push(LinkedSqlFile {
                rel_path: rel,
                abs_path: path,
                git_status: status,
            });
        }
    }
}

/// Parses `git status --porcelain` lines relative to `root`.
pub fn parse_git_porcelain(output: &str, prefix_in_repo: &str) -> HashMap<String, GitFileStatus> {
    let mut map = HashMap::new();
    let norm_prefix = prefix_in_repo.trim_matches('/');
    for line in output.lines() {
        if line.len() < 4 {
            continue;
        }
        let xy = &line[..2];
        let raw_path = line[3..].trim().trim_matches('"');
        let path = raw_path
            .rsplit_once(" -> ")
            .map(|(_, dst)| dst)
            .unwrap_or(raw_path)
            .replace('\\', "/");
        let rel = if norm_prefix.is_empty() {
            path
        } else if let Some(stripped) = path.strip_prefix(&format!("{norm_prefix}/")) {
            stripped.to_string()
        } else {
            continue;
        };
        let status = if xy == "??" {
            GitFileStatus::Untracked
        } else if xy.contains('D') {
            GitFileStatus::Deleted
        } else if xy.contains('A') {
            GitFileStatus::Added
        } else if xy.contains('M') || xy.contains('R') {
            GitFileStatus::Modified
        } else {
            continue;
        };
        map.insert(rel, status);
    }
    map
}

fn git_status_map(root: &Path) -> HashMap<String, GitFileStatus> {
    let prefix = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--show-prefix"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "--untracked-files=all", "."])
        .output()
    else {
        return HashMap::new();
    };
    if !out.status.success() {
        return HashMap::new();
    }
    parse_git_porcelain(&String::from_utf8_lossy(&out.stdout), &prefix)
}

/// Safely creates a new `.sql` file inside `root`, rejecting path traversal or absolute paths.
pub fn create_linked_sql_file(root: &Path, raw_name: &str) -> Result<PathBuf, String> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return Err(tr("Enter a file name").into());
    }
    let rel = if trimmed.to_ascii_lowercase().ends_with(".sql") {
        PathBuf::from(trimmed)
    } else {
        PathBuf::from(format!("{trimmed}.sql"))
    };
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return Err(tr("File name must stay inside the linked folder").into());
    }
    let full = root.join(&rel);
    if full.exists() {
        return Err(trf!("File already exists: {path}", path = rel.display()));
    }
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|e| trf!("Could not create folder: {err}", err = e))?;
    }
    std::fs::write(&full, "-- New query\n").map_err(|e| trf!("Could not write file: {err}", err = e))?;
    Ok(full)
}

/// Assigns `object` into virtual sidebar `folder` for `worktree_key` (moving it out of any
/// previous folder in the same worktree so each object lives in at most one folder).
pub fn assign_object_to_folder(
    all_folders: &mut BTreeMap<String, BTreeMap<String, Vec<String>>>,
    worktree_key: &str,
    folder: &str,
    object: &str,
) {
    let folder = folder.trim();
    if folder.is_empty() || object.trim().is_empty() {
        return;
    }
    let map = all_folders.entry(worktree_key.to_string()).or_default();
    for items in map.values_mut() {
        items.retain(|o| o != object);
    }
    map.retain(|name, items| name == folder || !items.is_empty());
    let entry = map.entry(folder.to_string()).or_default();
    if !entry.iter().any(|o| o == object) {
        entry.push(object.to_string());
        entry.sort();
    }
}

/// Removes `object` from whichever virtual folder contains it in `worktree_key`.
pub fn remove_object_from_folder(
    all_folders: &mut BTreeMap<String, BTreeMap<String, Vec<String>>>,
    worktree_key: &str,
    object: &str,
) {
    let Some(map) = all_folders.get_mut(worktree_key) else {
        return;
    };
    for items in map.values_mut() {
        items.retain(|o| o != object);
    }
    map.retain(|_, items| !items.is_empty());
    if map.is_empty() {
        all_folders.remove(worktree_key);
    }
}

/// Deletes an entire virtual folder in `worktree_key`.
pub fn delete_table_folder(
    all_folders: &mut BTreeMap<String, BTreeMap<String, Vec<String>>>,
    worktree_key: &str,
    folder: &str,
) {
    if let Some(map) = all_folders.get_mut(worktree_key) {
        map.remove(folder);
        if map.is_empty() {
            all_folders.remove(worktree_key);
        }
    }
}

/// Returns the virtual folder currently containing `object`, if any.
pub fn object_folder_name<'a>(
    all_folders: &'a BTreeMap<String, BTreeMap<String, Vec<String>>>,
    worktree_key: &str,
    object: &str,
) -> Option<&'a str> {
    let map = all_folders.get(worktree_key)?;
    map.iter()
        .find(|(_, items)| items.iter().any(|o| o == object))
        .map(|(name, _)| name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_sql_files_and_parses_git_porcelain() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("01_users.sql"), "SELECT 1;").unwrap();
        std::fs::create_dir_all(dir.path().join("reports")).unwrap();
        std::fs::write(dir.path().join("reports/daily.sql"), "SELECT 2;").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "ignore me").unwrap();

        let files = scan_linked_sql_folder(dir.path()).unwrap();
        let rels: Vec<&str> = files.iter().map(|f| f.rel_path.as_str()).collect();
        assert_eq!(rels, vec!["01_users.sql", "reports/daily.sql"]);

        let porcelain = " M sql/01_users.sql\nA  sql/new.sql\n?? sql/reports/daily.sql\n";
        let map = parse_git_porcelain(porcelain, "sql/");
        assert_eq!(map.get("01_users.sql"), Some(&GitFileStatus::Modified));
        assert_eq!(map.get("new.sql"), Some(&GitFileStatus::Added));
        assert_eq!(map.get("reports/daily.sql"), Some(&GitFileStatus::Untracked));
    }

    #[test]
    fn create_file_rejects_traversal_and_creates_sql() {
        let dir = tempfile::tempdir().unwrap();
        assert!(create_linked_sql_file(dir.path(), "../escape.sql").is_err());
        let created = create_linked_sql_file(dir.path(), "analytics/revenue").unwrap();
        assert!(created.ends_with("analytics/revenue.sql"));
        assert!(created.exists());
    }

    #[test]
    fn virtual_table_folders_move_and_cleanup() {
        let mut folders = BTreeMap::new();
        assign_object_to_folder(&mut folders, "c1::app", "Core", "users");
        assign_object_to_folder(&mut folders, "c1::app", "Core", "orders");
        assert_eq!(object_folder_name(&folders, "c1::app", "users"), Some("Core"));

        // Moving `users` to Analytics removes it from Core.
        assign_object_to_folder(&mut folders, "c1::app", "Analytics", "users");
        assert_eq!(
            object_folder_name(&folders, "c1::app", "users"),
            Some("Analytics")
        );
        assert_eq!(folders["c1::app"]["Core"], vec!["orders"]);

        remove_object_from_folder(&mut folders, "c1::app", "orders");
        assert!(!folders["c1::app"].contains_key("Core"));

        delete_table_folder(&mut folders, "c1::app", "Analytics");
        assert!(folders.is_empty());
    }
}
