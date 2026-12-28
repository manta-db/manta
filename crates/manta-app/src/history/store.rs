//! The run log on disk: one SQLite file, one row per run.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use manta_core::connection::WorktreeKey;
use rusqlite::types::Value;
use rusqlite::{Connection, Row, params, params_from_iter};

use crate::query_library::{HistoryItem, RunOutcome};

use super::{
    Filter, NewRun, Outcome, OutcomeFilter, RETENTION_MS, RETENTION_RUNS, Run, Scope, Source,
};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS runs (
    id INTEGER PRIMARY KEY,
    connection_id TEXT NOT NULL,
    connection_name TEXT NOT NULL,
    database TEXT NOT NULL,
    source TEXT NOT NULL,
    sql TEXT NOT NULL,
    sql_lower TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    count INTEGER,
    error TEXT
);
CREATE INDEX IF NOT EXISTS runs_at ON runs (at_ms);
CREATE INDEX IF NOT EXISTS runs_db_at ON runs (connection_id, database, at_ms);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

const COLUMNS: &str = "id, connection_id, connection_name, database, source, sql, at_ms, duration_ms, outcome, count, error";

/// The run log. Every method takes `&self`; access is serialized by an inner lock, so the store
/// can be shared with background threads.
pub struct HistoryStore {
    conn: Mutex<Connection>,
    /// False when the file was unusable and the log lives in memory for this session.
    persistent: bool,
}

impl HistoryStore {
    /// Opens (or creates) the log at `path`, readable by the owner only (SQL text can hold
    /// sensitive literals). A file that is not a usable log is renamed to
    /// `<name>.corrupt-<now_ms>` and a fresh one is created; if even that fails, the log lives in
    /// memory for this session.
    pub fn open(path: &Path, now_ms: u64) -> Self {
        let (conn, persistent) = match open_file(path) {
            Ok(conn) => (conn, true),
            Err(e) => {
                let mut aside = path.as_os_str().to_owned();
                aside.push(format!(".corrupt-{now_ms}"));
                log::warn!(
                    "{} is unusable ({e}); moving it aside to {}",
                    path.display(),
                    Path::new(&aside).display()
                );
                if path.exists()
                    && let Err(e) = std::fs::rename(path, &aside)
                {
                    log::warn!("cannot move {} aside: {e}", path.display());
                }
                for suffix in ["-wal", "-shm"] {
                    let mut sibling = path.as_os_str().to_owned();
                    sibling.push(suffix);
                    let _ = std::fs::remove_file(sibling);
                }
                match open_file(path) {
                    Ok(conn) => (conn, true),
                    Err(e) => {
                        log::warn!(
                            "cannot create {} ({e}); history is kept in memory",
                            path.display()
                        );
                        let conn = Connection::open_in_memory().expect("in-memory SQLite");
                        conn.execute_batch(SCHEMA).expect("history schema");
                        (conn, false)
                    }
                }
            }
        };
        Self {
            conn: Mutex::new(conn),
            persistent,
        }
    }

    /// Whether the log is on disk (false: in memory for this session, see [`Self::open`]).
    pub fn is_persistent(&self) -> bool {
        self.persistent
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records `run`; `None` (nothing written) when its SQL is blank.
    pub fn record(&self, run: &NewRun) -> rusqlite::Result<Option<i64>> {
        let conn = self.conn();
        if !insert(&conn, run)? {
            return Ok(None);
        }
        Ok(Some(conn.last_insert_rowid()))
    }

    /// Records every run with SQL in one transaction; returns how many were written.
    pub fn record_many(&self, runs: &[NewRun]) -> rusqlite::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut written = 0;
        for run in runs {
            written += usize::from(insert(&tx, run)?);
        }
        tx.commit()?;
        Ok(written)
    }

    /// The runs matching `filter`, newest first, skipping `offset` and returning at most `limit`.
    pub fn query(
        &self,
        filter: &Filter,
        limit: usize,
        offset: usize,
    ) -> rusqlite::Result<Vec<Run>> {
        let (clause, mut values) = where_clause(filter);
        values.push(Value::Integer(limit as i64));
        values.push(Value::Integer(offset as i64));
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM runs WHERE {clause} ORDER BY at_ms DESC, id DESC LIMIT ? OFFSET ?"
        ))?;
        let runs = stmt
            .query_map(params_from_iter(values), read_run)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(runs)
    }

    /// How many runs match `filter`.
    pub fn count(&self, filter: &Filter) -> rusqlite::Result<u64> {
        let (clause, values) = where_clause(filter);
        self.conn().query_row(
            &format!("SELECT COUNT(*) FROM runs WHERE {clause}"),
            params_from_iter(values),
            |row| row.get::<_, i64>(0).map(|n| n as u64),
        )
    }

    /// Deletes run `id`; false when there was none.
    pub fn delete(&self, id: i64) -> rusqlite::Result<bool> {
        Ok(self.conn().execute("DELETE FROM runs WHERE id = ?", [id])? > 0)
    }

    /// Deletes every run matching `filter`; returns how many.
    pub fn delete_matching(&self, filter: &Filter) -> rusqlite::Result<usize> {
        let (clause, values) = where_clause(filter);
        self.conn().execute(
            &format!("DELETE FROM runs WHERE {clause}"),
            params_from_iter(values),
        )
    }

    /// Deletes every run of a deleted connection; returns how many.
    pub fn forget_connection(&self, connection_id: &str) -> rusqlite::Result<usize> {
        self.conn()
            .execute("DELETE FROM runs WHERE connection_id = ?", [connection_id])
    }

    /// Drops runs older than [`RETENTION_MS`], then all but the newest [`RETENTION_RUNS`];
    /// returns how many were dropped.
    pub fn prune(&self, now_ms: u64) -> rusqlite::Result<usize> {
        self.prune_with_retention(now_ms, RETENTION_MS)
    }

    /// Drops runs older than `retention_ms`, then all but the newest [`RETENTION_RUNS`];
    /// returns how many were dropped.
    pub fn prune_with_retention(&self, now_ms: u64, retention_ms: u64) -> rusqlite::Result<usize> {
        let conn = self.conn();
        let old = conn.execute(
            "DELETE FROM runs WHERE at_ms < ?",
            [now_ms.saturating_sub(retention_ms) as i64],
        )?;
        let over = conn.execute(
            "DELETE FROM runs WHERE id IN
                (SELECT id FROM runs ORDER BY at_ms DESC, id DESC LIMIT -1 OFFSET ?)",
            [RETENTION_RUNS as i64],
        )?;
        Ok(old + over)
    }
}

impl HistoryStore {
    /// Imports the history kept in `queries.json` before this log existed (as Runs of unknown
    /// connection name), and notes that it did, in one transaction.
    pub fn import_legacy(&self, entries: &[(WorktreeKey, HistoryItem)]) -> rusqlite::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut written = 0;
        for (key, item) in entries {
            let run = NewRun {
                connection_id: key.connection_id.clone(),
                connection_name: String::new(),
                database: key.database.clone(),
                source: Source::Query,
                sql: item.sql.clone(),
                at_ms: item.at_ms,
                duration_ms: item.duration_ms,
                outcome: match &item.outcome {
                    RunOutcome::Rows(n) => Outcome::Rows(*n),
                    RunOutcome::Affected(n) => Outcome::Affected(*n),
                    RunOutcome::Error(message) => Outcome::Error(message.clone()),
                },
            };
            written += usize::from(insert(&tx, &run)?);
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('legacy_imported', '1')",
            [],
        )?;
        tx.commit()?;
        Ok(written)
    }

    /// Whether [`Self::import_legacy`] already ran.
    pub fn legacy_imported(&self) -> rusqlite::Result<bool> {
        self.conn().query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'legacy_imported')",
            [],
            |row| row.get(0),
        )
    }
}

/// Opens the file (created owner-only), switches to WAL and makes sure the schema exists.
fn open_file(path: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    restrict(path)?;
    let conn = Connection::open(path)?;
    conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

/// Creates `path` readable by the owner only, or narrows an existing file to that.
fn restrict(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        if path.exists() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        } else {
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Inserts `run` unless its SQL is blank; true when written.
fn insert(conn: &Connection, run: &NewRun) -> rusqlite::Result<bool> {
    let sql = run.sql.trim();
    if sql.is_empty() {
        return Ok(false);
    }
    let (outcome, count, error) = match &run.outcome {
        Outcome::Rows(n) => ("rows", Some(*n as i64), None),
        Outcome::Affected(n) => ("affected", Some(*n as i64), None),
        // An older version shows it as "0 affected".
        Outcome::Done => ("affected", None, None),
        Outcome::Plan => ("plan", None, None),
        Outcome::Error(message) => ("error", None, Some(message.as_str())),
    };
    conn.execute(
        "INSERT INTO runs (connection_id, connection_name, database, source, sql, sql_lower,
            at_ms, duration_ms, outcome, count, error)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            run.connection_id,
            run.connection_name,
            run.database,
            run.source.as_str(),
            sql,
            sql.to_lowercase(),
            run.at_ms as i64,
            run.duration_ms as i64,
            outcome,
            count,
            error,
        ],
    )?;
    Ok(true)
}

fn read_run(row: &Row<'_>) -> rusqlite::Result<Run> {
    let known = row.get::<_, Option<i64>>(9)?;
    let count = known.unwrap_or(0) as u64;
    let outcome = match row.get::<_, String>(8)?.as_str() {
        "rows" => Outcome::Rows(count),
        "affected" if known.is_none() => Outcome::Done,
        "affected" => Outcome::Affected(count),
        "plan" => Outcome::Plan,
        _ => Outcome::Error(row.get::<_, Option<String>>(10)?.unwrap_or_default()),
    };
    Ok(Run {
        id: row.get(0)?,
        connection_id: row.get(1)?,
        connection_name: row.get(2)?,
        database: row.get(3)?,
        source: Source::parse(&row.get::<_, String>(4)?).unwrap_or(Source::Query),
        sql: row.get(5)?,
        at_ms: row.get::<_, i64>(6)? as u64,
        duration_ms: row.get::<_, i64>(7)? as u64,
        outcome,
    })
}

/// The `WHERE` condition of `filter` and its parameters, in order.
fn where_clause(filter: &Filter) -> (String, Vec<Value>) {
    let mut parts = vec!["1".to_string()];
    let mut values = Vec::new();
    match &filter.scope {
        Scope::Database(key) => {
            parts.push("connection_id = ? AND database = ?".into());
            values.push(Value::Text(key.connection_id.clone()));
            values.push(Value::Text(key.database.clone()));
        }
        Scope::Connection(id) => {
            parts.push("connection_id = ?".into());
            values.push(Value::Text(id.clone()));
        }
        Scope::All => {}
    }
    match filter.outcome {
        OutcomeFilter::Any => {}
        OutcomeFilter::Succeeded => parts.push("outcome <> 'error'".into()),
        OutcomeFilter::Failed => parts.push("outcome = 'error'".into()),
    }
    if let Some(since) = filter.since_ms {
        parts.push("at_ms >= ?".into());
        values.push(Value::Integer(since as i64));
    }
    for word in &filter.words {
        parts.push(r"sql_lower LIKE ? ESCAPE '\'".into());
        let escaped = word
            .replace('\\', r"\\")
            .replace('%', r"\%")
            .replace('_', r"\_");
        values.push(Value::Text(format!("%{escaped}%")));
    }
    (parts.join(" AND "), values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::*;
    use manta_core::connection::WorktreeKey;

    fn open(dir: &tempfile::TempDir) -> HistoryStore {
        HistoryStore::open(&dir.path().join("history.db"), 0)
    }

    fn run(conn: &str, db: &str, sql: &str, at_ms: u64, outcome: Outcome) -> NewRun {
        NewRun {
            connection_id: conn.into(),
            connection_name: format!("{conn} name"),
            database: db.into(),
            source: Source::Query,
            sql: sql.into(),
            at_ms,
            duration_ms: 3,
            outcome,
        }
    }

    fn ok(conn: &str, db: &str, sql: &str, at_ms: u64) -> NewRun {
        run(conn, db, sql, at_ms, Outcome::Rows(1))
    }

    fn sqls(runs: &[Run]) -> Vec<&str> {
        runs.iter().map(|r| r.sql.as_str()).collect()
    }

    fn all() -> Filter {
        Filter::new(Scope::All)
    }

    #[test]
    fn every_run_is_its_own_entry_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        s.record(&ok("c1", "a", "select 1", 1)).unwrap();
        s.record(&ok("c1", "a", "select 2", 2)).unwrap();
        s.record(&ok("c1", "a", "select 1", 3)).unwrap();
        assert_eq!(s.record(&ok("c1", "a", "  \n ", 4)).unwrap(), None);
        let got = s.query(&all(), 10, 0).unwrap();
        assert_eq!(sqls(&got), ["select 1", "select 2", "select 1"]);
        assert_eq!(got[0].connection_name, "c1 name");
        assert!(got[0].is_of(&WorktreeKey::new("c1", "a")));
    }

    #[test]
    fn outcomes_and_sources_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        let runs = [
            (Source::Query, Outcome::Rows(12)),
            (Source::Query, Outcome::Affected(4)),
            (Source::Query, Outcome::Done),
            (Source::ExplainAnalyze, Outcome::Plan),
            (Source::Explain, Outcome::Error("boom\nline 2".into())),
            (Source::Schema, Outcome::Affected(0)),
        ];
        for (i, (source, outcome)) in runs.iter().enumerate() {
            let mut r = run("c1", "a", &format!("q{i}"), i as u64, outcome.clone());
            r.source = *source;
            r.duration_ms = 10 + i as u64;
            s.record(&r).unwrap();
        }
        let mut got = s.query(&all(), 10, 0).unwrap();
        got.reverse();
        for (i, (source, outcome)) in runs.iter().enumerate() {
            assert_eq!((got[i].source, &got[i].outcome), (*source, outcome));
            assert_eq!(got[i].duration_ms, 10 + i as u64);
        }
    }

    #[test]
    fn scope_outcome_and_time_filters() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        s.record(&ok("c1", "a", "q1", 1)).unwrap();
        s.record(&ok("c1", "b", "q2", 2)).unwrap();
        s.record(&run("c2", "a", "q3", 3, Outcome::Error("x".into())))
            .unwrap();
        let db = Filter::new(Scope::Database(WorktreeKey::new("c1", "a")));
        let conn = Filter::new(Scope::Connection("c1".into()));
        assert_eq!(sqls(&s.query(&db, 10, 0).unwrap()), ["q1"]);
        assert_eq!(sqls(&s.query(&conn, 10, 0).unwrap()), ["q2", "q1"]);
        assert_eq!(
            (
                s.count(&db).unwrap(),
                s.count(&conn).unwrap(),
                s.count(&all()).unwrap()
            ),
            (1, 2, 3)
        );
        let failed = Filter {
            outcome: OutcomeFilter::Failed,
            ..all()
        };
        let succeeded = Filter {
            outcome: OutcomeFilter::Succeeded,
            ..all()
        };
        assert_eq!(sqls(&s.query(&failed, 10, 0).unwrap()), ["q3"]);
        assert_eq!(sqls(&s.query(&succeeded, 10, 0).unwrap()), ["q2", "q1"]);
        let recent = Filter {
            since_ms: Some(2),
            ..all()
        };
        assert_eq!(sqls(&s.query(&recent, 10, 0).unwrap()), ["q3", "q2"]);
    }

    #[test]
    fn every_word_must_match_ignoring_case_in_any_script() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        s.record(&ok("c1", "a", "SELECT * FROM Người WHERE Tên = 'An'", 1))
            .unwrap();
        s.record(&ok("c1", "a", "select * from người", 2)).unwrap();
        assert_eq!(Filter::words_from("  NGƯỜI   tên "), ["người", "tên"]);
        let f = Filter {
            words: Filter::words_from("NGƯỜI tên"),
            ..all()
        };
        assert_eq!(
            sqls(&s.query(&f, 10, 0).unwrap()),
            ["SELECT * FROM Người WHERE Tên = 'An'"]
        );
    }

    #[test]
    fn like_wildcards_are_literal() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        for (i, sql) in [
            "select 100%",
            "select 1000",
            "select a_b",
            "select axb",
            r"select a\b",
        ]
        .iter()
        .enumerate()
        {
            s.record(&ok("c1", "a", sql, i as u64)).unwrap();
        }
        let find = |w: &str| {
            let f = Filter {
                words: vec![w.to_string()],
                ..all()
            };
            s.query(&f, 10, 0)
                .unwrap()
                .into_iter()
                .map(|r| r.sql)
                .collect::<Vec<_>>()
        };
        assert_eq!(find("100%"), ["select 100%"]);
        assert_eq!(find("a_b"), ["select a_b"]);
        assert_eq!(find(r"a\b"), [r"select a\b"]);
    }

    #[test]
    fn pages_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        for i in 1..=5 {
            s.record(&ok("c1", "a", &format!("q{i}"), i)).unwrap();
        }
        assert_eq!(sqls(&s.query(&all(), 2, 0).unwrap()), ["q5", "q4"]);
        assert_eq!(sqls(&s.query(&all(), 2, 2).unwrap()), ["q3", "q2"]);
        assert_eq!(sqls(&s.query(&all(), 2, 4).unwrap()), ["q1"]);
    }

    #[test]
    fn delete_one_matching_and_a_connection() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        let id = s.record(&ok("c1", "a", "q1", 1)).unwrap().unwrap();
        s.record(&run("c1", "a", "q2", 2, Outcome::Error("x".into())))
            .unwrap();
        s.record(&ok("c2", "a", "q3", 3)).unwrap();
        assert!(s.delete(id).unwrap());
        assert!(!s.delete(id).unwrap());
        let failed = Filter {
            outcome: OutcomeFilter::Failed,
            ..all()
        };
        assert_eq!(s.delete_matching(&failed).unwrap(), 1);
        assert_eq!(s.forget_connection("c2").unwrap(), 1);
        assert_eq!(s.count(&all()).unwrap(), 0);
    }

    #[test]
    fn prune_drops_old_runs_then_keeps_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        let now = 200 * 86_400_000;
        s.record(&ok("c1", "a", "too old", now - RETENTION_MS - 1))
            .unwrap();
        let bulk: Vec<NewRun> = (0..RETENTION_RUNS as u64 + 3)
            .map(|i| ok("c1", "a", &format!("q{i}"), now - 1_000_000 + i))
            .collect();
        assert_eq!(s.record_many(&bulk).unwrap(), RETENTION_RUNS + 3);
        assert_eq!(s.prune(now).unwrap(), 4);
        assert_eq!(s.count(&all()).unwrap(), RETENTION_RUNS as u64);
        let oldest = s.query(&all(), 1, RETENTION_RUNS - 1).unwrap();
        assert_eq!(sqls(&oldest), ["q3"]);
    }

    #[test]
    fn prune_with_retention_respects_custom_window() {
        let dir = tempfile::tempdir().unwrap();
        let s = open(&dir);
        let day = 86_400_000;
        let now = 200 * day;
        s.record(&ok("c1", "a", "aged40", now - 40 * day)).unwrap();
        s.record(&ok("c1", "a", "recent10", now - 10 * day))
            .unwrap();

        assert_eq!(s.prune_with_retention(now, 90 * day).unwrap(), 0);
        assert_eq!(sqls(&s.query(&all(), 10, 0).unwrap()), ["recent10", "aged40"]);

        assert_eq!(s.prune_with_retention(now, 30 * day).unwrap(), 1);
        assert_eq!(sqls(&s.query(&all(), 10, 0).unwrap()), ["recent10"]);
    }

    #[test]
    fn corrupt_file_is_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        std::fs::write(&path, "not a database").unwrap();
        let s = HistoryStore::open(&path, 42);
        s.record(&ok("c1", "a", "q1", 1)).unwrap();
        assert_eq!(s.count(&all()).unwrap(), 1);
        let aside = dir.path().join("history.db.corrupt-42");
        assert_eq!(std::fs::read_to_string(aside).unwrap(), "not a database");
    }

    #[cfg(unix)]
    #[test]
    fn file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("manta").join("history.db");
        HistoryStore::open(&path, 0)
            .record(&ok("c1", "a", "q", 1))
            .unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn unwritable_location_falls_back_to_memory() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let s = HistoryStore::open(&dir.path().join("history.db"), 0);
        let recorded = s.record(&ok("c1", "a", "q", 1));
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(recorded.unwrap().is_some());
        assert_eq!(s.count(&all()).unwrap(), 1);
    }
}
