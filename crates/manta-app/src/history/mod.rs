//! Query history: every Run and Explain the user starts in a Query tab, kept as a log in
//! `<data_dir>/manta/history.db` (see [`HistoryStore`]).
//!
//! GPUI-free so it can be unit-tested; the app wraps the store in an entity that writes off the
//! UI thread.

use manta_core::connection::WorktreeKey;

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
