//! Query history: every Run and Explain the user starts in a Query tab, kept as a log in
//! `<data_dir>/manta/history.db` (see [`HistoryStore`]).
//!
//! GPUI-free so it can be unit-tested; the app wraps the store in an entity that writes off the
//! UI thread.

use crate::i18n::tr;
use std::path::Path;

use manta_core::classifier::QueryClassifier;
use manta_core::connection::{EngineKind, WorktreeKey};

use crate::query_library::QueryLibrary;
use crate::query_params::param_names;

pub mod format;
pub mod insights;
pub mod listing;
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
    /// Schema Editor DDL commit.
    Schema,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Explain => "explain",
            Self::ExplainAnalyze => "explain_analyze",
            Self::Schema => "schema",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "query" => Some(Self::Query),
            "explain" => Some(Self::Explain),
            "explain_analyze" => Some(Self::ExplainAnalyze),
            "schema" => Some(Self::Schema),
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
    /// A write that changed nobody knows how much.
    Done,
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
            Self::Any => tr("All results"),
            Self::Succeeded => tr("Succeeded"),
            Self::Failed => tr("Failed"),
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
            Self::Database => tr("This database"),
            Self::Connection => tr("This connection"),
            Self::All => tr("All"),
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
            Self::All => tr("All time"),
            Self::LastHour => tr("Last hour"),
            Self::Today => tr("Today"),
            Self::Last7Days => tr("Last 7 days"),
            Self::Last4Weeks => tr("Last 4 weeks"),
        }
    }
}

/// What the user picked in the History drawer: scope, outcome, time range and search text.
/// The filter is rebuilt from it on every load, so a time range follows the clock.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FilterChoices {
    pub scope: ScopeKind,
    pub outcome: OutcomeFilter,
    pub range: TimeRange,
    pub text: String,
}

impl FilterChoices {
    /// The filter these choices mean for a tab of `key` at `now_ms`.
    pub fn filter<Tz: chrono::TimeZone>(&self, key: &WorktreeKey, now_ms: u64, tz: &Tz) -> Filter {
        Filter {
            scope: self.scope.scope(key),
            outcome: self.outcome,
            since_ms: format::since_ms(self.range, now_ms, tz),
            words: Filter::words_from(&self.text),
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

/// How an Explain is recorded: as Explain Analyze only where it really measures the run (on
/// other engines Analyze falls back to a plain EXPLAIN, see [`crate::explain::explain_sql`]).
pub fn explain_source(analyze: bool, engine: EngineKind) -> Source {
    if analyze && crate::explain::supports_analyze(engine) {
        Source::ExplainAnalyze
    } else {
        Source::Explain
    }
}

/// What a new Query tab does once it opens with a run's SQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabStart {
    Run,
    Explain,
    ExplainAnalyze,
    /// Ask for a name to save the text under.
    Name,
}

/// What "Run in new tab" starts for a run's SQL: nothing when the text has parameters (they
/// need values first); Explain again for an Explain; otherwise the same kind of run, but only
/// for a read, so a write never re-runs from the history by accident.
pub fn rerun_start(source: Source, engine: EngineKind, sql: &str) -> Option<TabStart> {
    if !param_names(engine, sql).is_empty() {
        return None;
    }
    let read = || QueryClassifier::classify(engine, sql).is_read_only();
    match source {
        Source::Explain => Some(TabStart::Explain),
        Source::Query => read().then_some(TabStart::Run),
        Source::ExplainAnalyze => read().then_some(TabStart::ExplainAnalyze),
        Source::Schema => None,
    }
}

/// The History drawer is never shorter than this.
pub const DRAWER_MIN_PX: f32 = 180.;
/// The editor above the drawer is never shorter than this.
pub const EDITOR_MIN_PX: f32 = 120.;
/// The drawer's share of the editor + drawer area until the user drags it.
pub const DEFAULT_SHARE: f32 = 0.5;

/// The drawer's share of the editor + drawer area (`body_top`, `body_height`) when its top edge
/// is dragged to `pointer_y`, keeping both minimums; [`DEFAULT_SHARE`] when they do not fit.
pub fn share_at(pointer_y: f32, body_top: f32, body_height: f32) -> f32 {
    if body_height < DRAWER_MIN_PX + EDITOR_MIN_PX {
        return DEFAULT_SHARE;
    }
    let drawer =
        (body_top + body_height - pointer_y).clamp(DRAWER_MIN_PX, body_height - EDITOR_MIN_PX);
    drawer / body_height
}

/// Moves the history kept in `queries.json` (before `history.db`) into `store`, then rewrites
/// `queries.json` without it (saved queries stay). Runs are imported once: when the rewrite failed
/// last time, the leftover arrays are only cleared. A failed import, or a store that only lives
/// in memory, leaves `queries.json` as it is. Returns how many runs were imported.
pub fn migrate_legacy(store: &HistoryStore, library: &mut QueryLibrary, path: &Path) -> usize {
    let legacy = library.legacy_history();
    if legacy.is_empty() {
        return 0;
    }
    // A log kept in memory would lose the runs at exit: keep them in queries.json for now.
    if !store.is_persistent() {
        log::warn!("history.db is not usable; the old query history stays in queries.json");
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

    #[test]
    fn filter_choices_follow_the_clock() {
        use chrono::{FixedOffset, TimeZone as _};
        let tz = FixedOffset::east_opt(7 * 3600).unwrap();
        let at = |d: u32, h: u32| {
            tz.with_ymd_and_hms(2026, 11, d, h, 0, 0)
                .unwrap()
                .timestamp_millis() as u64
        };
        let key = WorktreeKey::new("c1", "a");
        assert_eq!(
            FilterChoices::default().filter(&key, at(28, 9), &tz),
            Filter::new(Scope::Database(key.clone()))
        );
        let choices = FilterChoices {
            range: TimeRange::LastHour,
            text: "  Users ".into(),
            ..Default::default()
        };
        assert_eq!(
            choices.filter(&key, at(28, 9), &tz).since_ms,
            Some(at(28, 8))
        );
        let later = choices.filter(&key, at(28, 15), &tz);
        assert_eq!(later.since_ms, Some(at(28, 14)));
        assert_eq!(later.words, ["users"]);
        let today = FilterChoices {
            range: TimeRange::Today,
            ..Default::default()
        };
        assert_eq!(today.filter(&key, at(29, 1), &tz).since_ms, Some(at(29, 0)));
    }

    #[cfg(unix)]
    #[test]
    fn migration_skips_an_in_memory_store() {
        use std::os::unix::fs::PermissionsExt as _;
        let locked = tempfile::tempdir().unwrap();
        std::fs::set_permissions(locked.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let store = HistoryStore::open(&locked.path().join("history.db"), 0);
        std::fs::set_permissions(locked.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        if store.is_persistent() {
            return; // root ignores directory permissions
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("queries.json");
        std::fs::write(&path, LEGACY).unwrap();
        let mut library = QueryLibrary::load(&path, 0);
        assert_eq!(migrate_legacy(&store, &mut library, &path), 0);
        assert_eq!(library.legacy_history().len(), 2);
        assert_eq!(QueryLibrary::load(&path, 0).legacy_history().len(), 2);
    }

    #[test]
    fn explain_analyze_is_recorded_only_where_it_runs() {
        assert_eq!(
            explain_source(true, EngineKind::Postgres),
            Source::ExplainAnalyze
        );
        assert_eq!(
            explain_source(true, EngineKind::MySql),
            Source::ExplainAnalyze
        );
        // SQLite and MariaDB run a plain EXPLAIN when Analyze is asked for.
        assert_eq!(explain_source(true, EngineKind::Sqlite), Source::Explain);
        assert_eq!(explain_source(true, EngineKind::MariaDb), Source::Explain);
        assert_eq!(explain_source(false, EngineKind::Postgres), Source::Explain);
    }

    #[test]
    fn rerun_runs_only_reads_without_parameters() {
        let e = EngineKind::Sqlite;
        assert_eq!(
            rerun_start(Source::Query, e, "select 1"),
            Some(TabStart::Run)
        );
        assert_eq!(rerun_start(Source::Query, e, "delete from t"), None);
        assert_eq!(
            rerun_start(Source::Query, e, "select * from t where id = :id"),
            None
        );
        assert_eq!(
            rerun_start(Source::Explain, e, "delete from t"),
            Some(TabStart::Explain)
        );
        assert_eq!(
            rerun_start(Source::ExplainAnalyze, e, "select 1"),
            Some(TabStart::ExplainAnalyze)
        );
        assert_eq!(
            rerun_start(Source::ExplainAnalyze, e, "update t set x = 1"),
            None
        );
    }

    #[test]
    fn schema_source_round_trips_and_never_reruns() {
        assert_eq!(Source::Schema.as_str(), "schema");
        assert_eq!(Source::parse("schema"), Some(Source::Schema));
        for engine in [
            EngineKind::Postgres,
            EngineKind::MySql,
            EngineKind::MariaDb,
            EngineKind::Sqlite,
        ] {
            assert_eq!(
                rerun_start(Source::Schema, engine, "CREATE TABLE t (id INT)"),
                None
            );
            assert_eq!(rerun_start(Source::Schema, engine, "SELECT 1"), None);
        }
    }

    #[test]
    fn drawer_share_keeps_both_minimums() {
        assert_eq!(share_at(400., 0., 800.), 0.5);
        assert_eq!(share_at(790., 0., 800.), 180. / 800.);
        assert_eq!(share_at(10., 0., 800.), 680. / 800.);
        assert_eq!(share_at(500., 100., 800.), 0.5);
        assert_eq!(share_at(100., 0., 250.), DEFAULT_SHARE);
    }
}
