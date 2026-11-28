//! Query history and saved queries, per database (worktree), persisted to
//! `<data_dir>/manta/queries.json`.
//!
//! GPUI-free so it can be unit-tested; the app wraps it in an entity that writes snapshots
//! through [`LibraryWriter`] on a background thread.

use std::path::Path;
use std::sync::{Arc, Mutex};

use manta_core::connection::WorktreeKey;
use serde::{Deserialize, Serialize};

/// Runs kept per database; older ones are dropped.
pub const HISTORY_CAP: usize = 500;
/// Characters of an error message kept in the history.
const ERROR_CHARS: usize = 300;

/// How a recorded run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum RunOutcome {
    /// A read returning this many rows.
    Rows(u64),
    /// A write affecting this many rows.
    Affected(u64),
    /// The run failed (first line of the message, shortened).
    Error(String),
}

impl RunOutcome {
    /// The first line of `message`, cut to a few hundred characters.
    pub fn error(message: &str) -> Self {
        let line = message.lines().next().unwrap_or_default().trim();
        let mut short: String = line.chars().take(ERROR_CHARS).collect();
        if short.len() < line.len() {
            short.push('…');
        }
        Self::Error(short)
    }
}

/// One run of a Query tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryItem {
    pub sql: String,
    pub at_ms: u64,
    pub duration_ms: u64,
    pub outcome: RunOutcome,
}

/// A named query of one database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedQuery {
    pub id: String,
    pub name: String,
    pub sql: String,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct WorktreeQueries {
    connection_id: String,
    database: String,
    /// Newest first. Only the history kept before `history.db` existed; read once to migrate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    history: Vec<HistoryItem>,
    #[serde(default)]
    saved: Vec<SavedQuery>,
}

impl WorktreeQueries {
    fn is(&self, key: &WorktreeKey) -> bool {
        self.connection_id == key.connection_id && self.database == key.database
    }
}

/// Every database's history and saved queries.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QueryLibrary {
    #[serde(default)]
    worktrees: Vec<WorktreeQueries>,
}

impl QueryLibrary {
    fn entry(&self, key: &WorktreeKey) -> Option<&WorktreeQueries> {
        self.worktrees.iter().find(|w| w.is(key))
    }

    fn entry_mut(&mut self, key: &WorktreeKey) -> &mut WorktreeQueries {
        match self.worktrees.iter().position(|w| w.is(key)) {
            Some(i) => &mut self.worktrees[i],
            None => {
                self.worktrees.push(WorktreeQueries {
                    connection_id: key.connection_id.clone(),
                    database: key.database.clone(),
                    ..Default::default()
                });
                self.worktrees.last_mut().expect("just pushed")
            }
        }
    }

    /// The database's runs, newest first.
    pub fn history(&self, key: &WorktreeKey) -> &[HistoryItem] {
        self.entry(key).map_or(&[], |w| w.history.as_slice())
    }

    /// Records a run at the top of the history. A text already in the history (ignoring
    /// surrounding whitespace) moves to the top instead of appearing twice; only the newest
    /// [`HISTORY_CAP`] runs are kept. Blank SQL is ignored.
    pub fn record_run(&mut self, key: &WorktreeKey, mut item: HistoryItem) {
        let trimmed = item.sql.trim();
        if trimmed.is_empty() {
            return;
        }
        item.sql = trimmed.to_string();
        let history = &mut self.entry_mut(key).history;
        history.retain(|h| h.sql != item.sql);
        history.insert(0, item);
        history.truncate(HISTORY_CAP);
    }

    /// The database's saved queries, sorted by name (ignoring case).
    pub fn saved(&self, key: &WorktreeKey) -> Vec<&SavedQuery> {
        let mut saved: Vec<&SavedQuery> = self
            .entry(key)
            .map_or(Vec::new(), |w| w.saved.iter().collect());
        saved.sort_by_key(|q| q.name.to_lowercase());
        saved
    }

    /// The saved query `id` of the database.
    pub fn saved_query(&self, key: &WorktreeKey, id: &str) -> Option<&SavedQuery> {
        self.entry(key)?.saved.iter().find(|q| q.id == id)
    }

    /// Saves `sql` under `name` (trimmed) and returns the new query's id. Fails on an empty
    /// name or one already used in this database (ignoring case).
    pub fn save_new(
        &mut self,
        key: &WorktreeKey,
        name: &str,
        sql: &str,
        now_ms: u64,
    ) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Enter a name".into());
        }
        let entry = self.entry_mut(key);
        if entry
            .saved
            .iter()
            .any(|q| q.name.to_lowercase() == name.to_lowercase())
        {
            return Err(format!("“{name}” already exists"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        entry.saved.push(SavedQuery {
            id: id.clone(),
            name: name.to_string(),
            sql: sql.to_string(),
            updated_ms: now_ms,
        });
        Ok(id)
    }

    /// Replaces the SQL of the saved query `id`; false when it no longer exists.
    pub fn update_sql(&mut self, key: &WorktreeKey, id: &str, sql: &str, now_ms: u64) -> bool {
        let Some(query) = self
            .worktrees
            .iter_mut()
            .find(|w| w.is(key))
            .and_then(|w| w.saved.iter_mut().find(|q| q.id == id))
        else {
            return false;
        };
        query.sql = sql.to_string();
        query.updated_ms = now_ms;
        true
    }

    /// Deletes the saved query `id`; false when it did not exist.
    pub fn delete_saved(&mut self, key: &WorktreeKey, id: &str) -> bool {
        let Some(entry) = self.worktrees.iter_mut().find(|w| w.is(key)) else {
            return false;
        };
        let before = entry.saved.len();
        entry.saved.retain(|q| q.id != id);
        entry.saved.len() != before
    }

    /// Every database's history from before `history.db`, with the database it ran on.
    pub fn legacy_history(&self) -> Vec<(WorktreeKey, HistoryItem)> {
        self.worktrees
            .iter()
            .flat_map(|w| {
                let key = WorktreeKey::new(&w.connection_id, &w.database);
                w.history.iter().map(move |h| (key.clone(), h.clone()))
            })
            .collect()
    }

    /// Drops the history arrays (after they moved to `history.db`); a database left with no
    /// saved queries is dropped too.
    pub fn clear_history(&mut self) {
        for w in &mut self.worktrees {
            w.history.clear();
        }
        self.worktrees.retain(|w| !w.saved.is_empty());
    }

    /// Drops everything recorded for a deleted connection.
    pub fn forget_connection(&mut self, connection_id: &str) {
        self.worktrees.retain(|w| w.connection_id != connection_id);
    }

    /// Reads the library at `path`. A missing file is an empty library; an unreadable one is
    /// renamed to `<name>.corrupt-<now_ms>` (so nothing is overwritten) and also starts empty.
    pub fn load(path: &Path, now_ms: u64) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                log::warn!("cannot read {}: {e}", path.display());
                return Self::default();
            }
        };
        match serde_json::from_str(&text) {
            Ok(library) => library,
            Err(e) => {
                let mut aside = path.as_os_str().to_owned();
                aside.push(format!(".corrupt-{now_ms}"));
                log::warn!(
                    "{} is unreadable ({e}); moved aside to {}",
                    path.display(),
                    Path::new(&aside).display()
                );
                if let Err(e) = std::fs::rename(path, &aside) {
                    log::warn!("cannot move {} aside: {e}", path.display());
                }
                Self::default()
            }
        }
    }

    /// Atomic write (temp file in the same directory, then rename), readable by the owner only:
    /// SQL text can hold sensitive literals.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write as _;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string(self).map_err(std::io::Error::other)?;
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

/// Hands library snapshots from the UI thread to a background writer. Writes are serialized
/// and always take the latest snapshot while holding the write lock, so an older library is
/// never written after a newer one and a slow disk never blocks [`Self::stage`].
#[derive(Debug, Clone, Default)]
pub struct LibraryWriter {
    pending: Arc<Mutex<Option<QueryLibrary>>>,
    write: Arc<Mutex<()>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl LibraryWriter {
    /// Queues `library` for the next flush (replacing any snapshot not yet written).
    pub fn stage(&self, library: QueryLibrary) {
        *lock(&self.pending) = Some(library);
    }

    /// Writes the queued snapshot, if any. A failed write is logged.
    pub fn flush(&self, path: &Path) {
        let _writing = lock(&self.write);
        let latest = lock(&self.pending).take();
        if let Some(library) = latest
            && let Err(e) = library.save(path)
        {
            log::warn!("cannot save {}: {e}", path.display());
        }
    }
}

/// The first non-blank line of `sql`, trimmed.
pub fn first_line(sql: &str) -> &str {
    sql.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
}

/// `just now`, `5 min ago`, `3 h ago` or `2 d ago`.
pub fn relative_time(at_ms: u64, now_ms: u64) -> String {
    let secs = now_ms.saturating_sub(at_ms) / 1000;
    match secs {
        0..60 => "just now".into(),
        60..3_600 => format!("{} min ago", secs / 60),
        3_600..86_400 => format!("{} h ago", secs / 3_600),
        _ => format!("{} d ago", secs / 86_400),
    }
}

/// `5 min ago · 12 rows · 34 ms`, `… · 3 affected · …` or `… · error`.
pub fn history_meta(item: &HistoryItem, now_ms: u64) -> String {
    let outcome = match &item.outcome {
        RunOutcome::Rows(1) => "1 row".to_string(),
        RunOutcome::Rows(n) => format!("{n} rows"),
        RunOutcome::Affected(n) => format!("{n} affected"),
        RunOutcome::Error(_) => "error".to_string(),
    };
    format!(
        "{} · {outcome} · {} ms",
        relative_time(item.at_ms, now_ms),
        item.duration_ms
    )
}

/// Indices of the runs whose SQL contains `filter` (ignoring case); every run when blank.
pub fn filter_history(items: &[HistoryItem], filter: &str) -> Vec<usize> {
    let filter = filter.trim().to_lowercase();
    items
        .iter()
        .enumerate()
        .filter(|(_, h)| filter.is_empty() || h.sql.to_lowercase().contains(&filter))
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(db: &str) -> WorktreeKey {
        WorktreeKey::new("c1", db)
    }

    fn run(sql: &str, at_ms: u64) -> HistoryItem {
        HistoryItem {
            sql: sql.into(),
            at_ms,
            duration_ms: 5,
            outcome: RunOutcome::Rows(1),
        }
    }

    #[test]
    fn history_is_newest_first_per_database() {
        let mut lib = QueryLibrary::default();
        lib.record_run(&key("a"), run("select 1", 1));
        lib.record_run(&key("a"), run("select 2", 2));
        lib.record_run(&key("b"), run("select 3", 3));
        let sqls: Vec<_> = lib.history(&key("a")).iter().map(|h| &h.sql).collect();
        assert_eq!(sqls, ["select 2", "select 1"]);
        assert_eq!(lib.history(&key("b")).len(), 1);
        assert!(lib.history(&key("c")).is_empty());
    }

    #[test]
    fn rerun_moves_to_top_and_blank_is_ignored() {
        let mut lib = QueryLibrary::default();
        lib.record_run(&key("a"), run("select 1", 1));
        lib.record_run(&key("a"), run("select 2", 2));
        lib.record_run(&key("a"), run("  select 1\n", 3));
        lib.record_run(&key("a"), run("   ", 4));
        let h = lib.history(&key("a"));
        assert_eq!(h.len(), 2);
        assert_eq!((h[0].sql.as_str(), h[0].at_ms), ("select 1", 3));
    }

    #[test]
    fn history_is_capped() {
        let mut lib = QueryLibrary::default();
        for i in 0..HISTORY_CAP as u64 + 10 {
            lib.record_run(&key("a"), run(&format!("select {i}"), i));
        }
        let h = lib.history(&key("a"));
        assert_eq!(h.len(), HISTORY_CAP);
        assert_eq!(h[0].sql, format!("select {}", HISTORY_CAP + 9));
    }

    #[test]
    fn error_outcome_keeps_first_line_shortened() {
        assert_eq!(
            RunOutcome::error("boom\nstack"),
            RunOutcome::Error("boom".into())
        );
        let RunOutcome::Error(long) = RunOutcome::error(&"x".repeat(1000)) else {
            panic!()
        };
        assert_eq!(long.chars().count(), ERROR_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn save_rules_and_sorting() {
        let mut lib = QueryLibrary::default();
        let k = key("a");
        assert!(lib.save_new(&k, "  ", "select 1", 1).is_err());
        let b = lib.save_new(&k, " beta ", "select 2", 1).unwrap();
        lib.save_new(&k, "Alpha", "select 1", 1).unwrap();
        assert!(lib.save_new(&k, "BETA", "x", 1).is_err());
        // Same name in another database is fine.
        lib.save_new(&key("b"), "beta", "x", 1).unwrap();
        let names: Vec<_> = lib.saved(&k).iter().map(|q| q.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta"]);
        assert_eq!(lib.saved_query(&k, &b).unwrap().sql, "select 2");
    }

    #[test]
    fn update_and_delete_saved() {
        let mut lib = QueryLibrary::default();
        let k = key("a");
        let id = lib.save_new(&k, "q", "select 1", 1).unwrap();
        assert!(lib.update_sql(&k, &id, "select 9", 7));
        let q = lib.saved_query(&k, &id).unwrap();
        assert_eq!((q.sql.as_str(), q.updated_ms), ("select 9", 7));
        assert!(!lib.update_sql(&key("b"), &id, "x", 8));
        assert!(lib.delete_saved(&k, &id));
        assert!(!lib.delete_saved(&k, &id));
        assert!(!lib.update_sql(&k, &id, "x", 9));
    }

    #[test]
    fn forget_connection_drops_only_its_databases() {
        let mut lib = QueryLibrary::default();
        lib.record_run(&key("a"), run("select 1", 1));
        lib.record_run(&WorktreeKey::new("c2", "a"), run("select 1", 1));
        lib.forget_connection("c1");
        assert!(lib.history(&key("a")).is_empty());
        assert_eq!(lib.history(&WorktreeKey::new("c2", "a")).len(), 1);
    }

    #[test]
    fn save_and_load_round_trip_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("manta").join("queries.json");
        let mut lib = QueryLibrary::default();
        lib.record_run(&key("a"), run("select 1", 1));
        lib.record_run(
            &key("a"),
            HistoryItem {
                outcome: RunOutcome::Error("nope".into()),
                ..run("select x", 2)
            },
        );
        lib.save_new(&key("a"), "q", "select 1", 1).unwrap();
        lib.save(&path).unwrap();
        assert_eq!(QueryLibrary::load(&path, 0), lib);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn missing_file_is_empty_and_corrupt_file_is_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queries.json");
        assert_eq!(QueryLibrary::load(&path, 0), QueryLibrary::default());
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(QueryLibrary::load(&path, 42), QueryLibrary::default());
        assert!(!path.exists());
        let aside = dir.path().join("queries.json.corrupt-42");
        assert_eq!(std::fs::read_to_string(aside).unwrap(), "{not json");
    }

    #[test]
    fn writer_writes_the_latest_snapshot_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queries.json");
        let writer = LibraryWriter::default();
        let mut lib = QueryLibrary::default();
        lib.record_run(&key("a"), run("select 1", 1));
        writer.stage(lib.clone());
        lib.record_run(&key("a"), run("select 2", 2));
        writer.stage(lib.clone());
        writer.flush(&path);
        assert_eq!(QueryLibrary::load(&path, 0), lib);
        std::fs::remove_file(&path).unwrap();
        writer.flush(&path); // Nothing staged: nothing written.
        assert!(!path.exists());
    }

    #[test]
    fn display_helpers() {
        assert_eq!(first_line("\n  select 1\nfrom t"), "select 1");
        assert_eq!(relative_time(0, 30_000), "just now");
        assert_eq!(relative_time(0, 5 * 60_000), "5 min ago");
        assert_eq!(relative_time(0, 3 * 3_600_000), "3 h ago");
        assert_eq!(relative_time(0, 2 * 86_400_000), "2 d ago");
        assert_eq!(history_meta(&run("x", 0), 0), "just now · 1 row · 5 ms");
        let items = [run("SELECT * FROM users", 0), run("select 1", 0)];
        assert_eq!(filter_history(&items, " Users "), [0]);
        assert_eq!(filter_history(&items, ""), [0, 1]);
    }
}
