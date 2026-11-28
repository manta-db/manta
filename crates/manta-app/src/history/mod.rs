//! Query history: every Run and Explain the user starts in a Query tab, kept as a log in
//! `<data_dir>/manta/history.db` (see [`HistoryStore`]).
//!
//! GPUI-free so it can be unit-tested; the app wraps the store in an entity that writes off the
//! UI thread.

use std::path::Path;

use manta_core::connection::WorktreeKey;

use crate::query_library::QueryLibrary;

pub mod format;
mod store;

pub use store::HistoryStore;

/// Entries loaded per page of the History list.
pub const PAGE: usize = 200;
/// Runs older than this are dropped.
pub const RETENTION_MS: u64 = 90 * 86_400_000;
/// At most this many runs are kept (the newest).
pub const RETENTION_RUNS: usize = 10_000;

/// What started a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Run (the text as written, a typed `EXPLAIN …` included).
    Query,
    /// Explain.
    Explain,
    /// Explain Analyze.
    ExplainAnalyze,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Explain => "explain",
            Self::ExplainAnalyze => "explain_analyze",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "query" => Some(Self::Query),
            "explain" => Some(Self::Explain),
            "explain_analyze" => Some(Self::ExplainAnalyze),
            _ => None,
        }
    }
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// A read returning this many rows.
    Rows(u64),
    /// A write affecting this many rows.
    Affected(u64),
    /// An Explain that showed a plan.
    Plan,
    /// The run failed with this message (kept whole).
    Error(String),
}

/// A run to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRun {
    pub connection_id: String,
    /// The connection's name when it ran.
    pub connection_name: String,
    pub database: String,
    pub source: Source,
    pub sql: String,
    pub at_ms: u64,
    pub duration_ms: u64,
    pub outcome: Outcome,
}

/// A recorded run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub id: i64,
    pub connection_id: String,
    pub connection_name: String,
    pub database: String,
    pub source: Source,
    pub sql: String,
    pub at_ms: u64,
    pub duration_ms: u64,
    pub outcome: Outcome,
}

impl Run {
    /// Whether the run was against `key`'s database.
    pub fn is_of(&self, key: &WorktreeKey) -> bool {
        self.connection_id == key.connection_id && self.database == key.database
    }
}

/// Which runs a filter looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Database(WorktreeKey),
    /// Every database of this connection id.
    Connection(String),
    All,
}

/// Which outcomes a filter keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutcomeFilter {
    #[default]
    Any,
    Succeeded,
    Failed,
}

impl OutcomeFilter {
    pub const ALL: [Self; 3] = [Self::Any, Self::Succeeded, Self::Failed];

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "All results",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
        }
    }
}

/// The scope choices of the History drawer, relative to its tab's database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScopeKind {
    #[default]
    Database,
    Connection,
    All,
}

impl ScopeKind {
    pub const ALL: [Self; 3] = [Self::Database, Self::Connection, Self::All];

    pub fn label(self) -> &'static str {
        match self {
            Self::Database => "This database",
            Self::Connection => "This connection",
            Self::All => "All",
        }
    }

    /// The scope this choice means for a tab of `key`.
    pub fn scope(self, key: &WorktreeKey) -> Scope {
        match self {
            Self::Database => Scope::Database(key.clone()),
            Self::Connection => Scope::Connection(key.connection_id.clone()),
            Self::All => Scope::All,
        }
    }
}

/// The time choices of the History drawer (see [`format::since_ms`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimeRange {
    #[default]
    All,
    LastHour,
    Today,
    Last7Days,
    Last4Weeks,
}

impl TimeRange {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::LastHour,
        Self::Today,
        Self::Last7Days,
        Self::Last4Weeks,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All time",
            Self::LastHour => "Last hour",
            Self::Today => "Today",
            Self::Last7Days => "Last 7 days",
            Self::Last4Weeks => "Last 4 weeks",
        }
    }
}

/// The runs to list: in `scope`, with the outcome, at or after `since_ms`, and containing every
/// word (lowercase).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub scope: Scope,
    pub outcome: OutcomeFilter,
    pub since_ms: Option<u64>,
    pub words: Vec<String>,
}

impl Filter {
    /// Every run of `scope`.
    pub fn new(scope: Scope) -> Self {
        Self {
            scope,
            outcome: OutcomeFilter::Any,
            since_ms: None,
            words: Vec::new(),
        }
    }

    /// The search words of `text`: split on whitespace, lowercased.
    pub fn words_from(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_lowercase).collect()
    }
}

/// Moves the history kept in `queries.json` (before `history.db`) into `store`, then rewrites
/// `queries.json` without it (saved queries stay). Runs are imported once: when the rewrite failed
/// last time, the leftover arrays are only cleared. A failed import leaves `queries.json` as it
/// is. Returns how many runs were imported.
pub fn migrate_legacy(store: &HistoryStore, library: &mut QueryLibrary, path: &Path) -> usize {
    let legacy = library.legacy_history();
    if legacy.is_empty() {
        return 0;
    }
    let imported = match store.legacy_imported() {
        Ok(true) => 0,
        Ok(false) => match store.import_legacy(&legacy) {
            Ok(n) => n,
            Err(e) => {
                log::warn!("cannot move the query history into history.db: {e}");
                return 0;
            }
        },
        Err(e) => {
            log::warn!("cannot read history.db: {e}");
            return 0;
        }
    };
    library.clear_history();
    if let Err(e) = library.save(path) {
        log::warn!("cannot rewrite {} without its history: {e}", path.display());
    }
    imported
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query_library::QueryLibrary;

    const LEGACY: &str = r#"{"worktrees":[{"connection_id":"c1","database":"a",
      "history":[{"sql":"select 2","at_ms":20,"duration_ms":4,"outcome":{"kind":"rows","value":3}},
                 {"sql":"update t set x = 1","at_ms":10,"duration_ms":2,"outcome":{"kind":"error","value":"boom"}}],
      "saved":[{"id":"q1","name":"Q","sql":"select 1","updated_ms":5}]}]}"#;

    #[test]
    fn migrates_legacy_history_once_and_keeps_saved_queries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queries.json");
        let store = HistoryStore::open(&dir.path().join("history.db"), 0);
        std::fs::write(&path, LEGACY).unwrap();
        let mut library = QueryLibrary::load(&path, 0);
        assert_eq!(migrate_legacy(&store, &mut library, &path), 2);

        let runs = store.query(&Filter::new(Scope::All), 10, 0).unwrap();
        let got: Vec<_> = runs
            .iter()
            .map(|r| (r.sql.as_str(), r.outcome.clone(), r.source))
            .collect();
        assert_eq!(
            got,
            [
                ("select 2", Outcome::Rows(3), Source::Query),
                (
                    "update t set x = 1",
                    Outcome::Error("boom".into()),
                    Source::Query
                ),
            ]
        );
        let key = WorktreeKey::new("c1", "a");
        let reread = QueryLibrary::load(&path, 0);
        assert!(reread.legacy_history().is_empty());
        assert_eq!(reread.saved_query(&key, "q1").unwrap().sql, "select 1");

        // queries.json could not be rewritten last time: the runs are not imported twice.
        std::fs::write(&path, LEGACY).unwrap();
        let mut library = QueryLibrary::load(&path, 0);
        assert_eq!(migrate_legacy(&store, &mut library, &path), 0);
        assert_eq!(store.count(&Filter::new(Scope::All)).unwrap(), 2);
        assert!(QueryLibrary::load(&path, 0).legacy_history().is_empty());
    }
}
