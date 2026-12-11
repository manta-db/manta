//! The Query editor's execution path against a real SQLite file, without the GPUI view:
//! every run goes through the shared execution policy.

use manta_app::query::{
    QUERY_ROW_LIMIT, completion_names, completions, run_query, run_query_with_limit, run_text,
};
use manta_core::MantaError;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{DriverAdapter, Value};
use manta_drivers::sqlite::SqliteDriver;

async fn driver(dir: &tempfile::TempDir) -> SqliteDriver {
    let mut cfg = ConnectionConfig::new("file", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(dir.path().join("q.db"));
    let d = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();
    d.execute_write(
        "main",
        "CREATE TABLE users(id integer primary key, name text);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1500)
         INSERT INTO users SELECT i, 'u' || i FROM n;",
    )
    .await
    .unwrap();
    d
}

async fn name_of(d: &SqliteDriver, id: i64) -> Value {
    let r = d
        .execute_read(
            "main",
            &format!("SELECT name FROM users WHERE id = {id}"),
            None,
        )
        .await
        .unwrap();
    r.rows[0][0].clone()
}

#[tokio::test]
async fn run_uses_policy() {
    let dir = tempfile::tempdir().unwrap();
    let d = driver(&dir).await;
    let run = |access, sql: &'static str| run_query(&d, EngineKind::Sqlite, access, "main", sql);

    // SELECT -> rows through execute_read, capped at the row limit.
    let read = run(
        AccessMode::ReadOnly,
        "SELECT id, name FROM users WHERE id <= 3",
    )
    .await
    .unwrap();
    assert!(!read.write);
    assert_eq!(read.result.rows.len(), 3);
    assert_eq!(read.result.rows[0][1], Value::Text("u1".into()));
    let all = run(AccessMode::ReadOnly, "SELECT * FROM users")
        .await
        .unwrap();
    assert_eq!(all.result.rows.len(), QUERY_ROW_LIMIT);
    assert!(all.result.truncated);
    assert!(all.summary().ends_with("truncated at 1000"));
    let capped = run_query_with_limit(
        &d,
        EngineKind::Sqlite,
        AccessMode::ReadOnly,
        "main",
        "SELECT * FROM users",
        50,
    )
    .await
    .unwrap();
    assert!(capped.summary().ends_with("truncated at 50"), "{}", capped.summary());

    // USE x -> the pooled-connection message, on every access mode.
    for access in [
        AccessMode::ReadOnly,
        AccessMode::ApprovalRequired,
        AccessMode::AutoApprove,
    ] {
        match run(access, "USE x").await {
            Err(MantaError::SessionSwitchBlocked(msg)) => {
                assert!(msg.contains("pooled connection"), "{msg}")
            }
            other => panic!("expected SessionSwitchBlocked, got {other:?}"),
        }
    }

    // DML on a ReadOnly connection is blocked by the policy and changes nothing.
    let blocked = run(
        AccessMode::ReadOnly,
        "UPDATE users SET name = 'x' WHERE id = 1",
    )
    .await;
    assert!(
        matches!(blocked, Err(MantaError::ReadOnlyBlocked(_))),
        "{blocked:?}"
    );
    // Multi-statement text is classified as a whole: a trailing write is still a write.
    let smuggled = run(AccessMode::ReadOnly, "SELECT 1; DELETE FROM users").await;
    assert!(
        matches!(smuggled, Err(MantaError::ReadOnlyBlocked(_))),
        "{smuggled:?}"
    );
    assert_eq!(name_of(&d, 1).await, Value::Text("u1".into()));

    // The human is the approver: ApprovalRequired and AutoApprove both run via execute_write.
    let updated = run(
        AccessMode::ApprovalRequired,
        "UPDATE users SET name = 'x' WHERE id <= 2",
    )
    .await
    .unwrap();
    assert!(updated.write);
    assert_eq!(updated.result.rows_affected, 2);
    assert!(updated.summary().starts_with("2 rows affected · "));
    assert_eq!(name_of(&d, 1).await, Value::Text("x".into()));
    let auto = run(
        AccessMode::AutoApprove,
        "UPDATE users SET name = 'y' WHERE id = 3",
    )
    .await
    .unwrap();
    assert_eq!(auto.result.rows_affected, 1);
    assert_eq!(name_of(&d, 3).await, Value::Text("y".into()));

    // Completion names come from the database's schema: tables and columns, deduplicated.
    let schema = d.get_schema("main", None).await.unwrap();
    assert_eq!(
        completion_names(&schema.objects),
        vec!["id", "name", "users"]
    );
}

#[test]
fn selection_runs_instead_of_the_whole_text() {
    let text = "SELECT 1;\nSELECT 2;";
    assert_eq!(run_text(text, ""), Some(text.to_string()));
    assert_eq!(run_text(text, "  \n"), Some(text.to_string()));
    assert_eq!(run_text(text, "SELECT 2;"), Some("SELECT 2;".to_string()));
    assert_eq!(run_text("  \n ", ""), None);
}

#[test]
fn completions_match_keywords_tables_and_columns_by_prefix() {
    let catalog = vec![
        "name".to_string(),
        "user_id".to_string(),
        "users".to_string(),
    ];
    assert_eq!(
        completions("us", &catalog),
        vec!["USING", "user_id", "users"]
    );
    assert_eq!(completions("sel", &catalog), vec!["SELECT"]);
    assert_eq!(completions("NA", &catalog), vec!["name"]);
    assert!(completions("", &catalog).is_empty());
    // A word typed in full is not offered again.
    assert!(!completions("users", &catalog).contains(&"users".to_string()));
}

/// Explain runs through the read path of a real SQLite file and comes back as a plan tree;
/// writes are refused before anything runs.
#[tokio::test]
async fn explain_reads_a_real_plan() {
    use manta_app::explain::run_explain;
    let dir = tempfile::tempdir().unwrap();
    let d = driver(&dir).await;
    let plan = run_explain(
        &d,
        EngineKind::Sqlite,
        AccessMode::ReadOnly,
        "main",
        "SELECT * FROM users a JOIN users b ON b.id = a.id WHERE a.name = 'x';",
        false,
    )
    .await
    .unwrap();
    let titles: Vec<String> = plan.rows().iter().map(|r| r.node.title()).collect();
    assert!(titles.iter().any(|t| t.starts_with("SCAN")), "{titles:?}");
    assert!(titles.iter().any(|t| t.starts_with("SEARCH")), "{titles:?}");

    let refused = run_explain(
        &d,
        EngineKind::Sqlite,
        AccessMode::AutoApprove,
        "main",
        "DELETE FROM users",
        false,
    )
    .await;
    assert!(refused.is_err());
    assert_eq!(name_of(&d, 1).await, Value::Text("u1".into()));
}

/// An `EXPLAIN QUERY PLAN …` typed by the user runs as a read and its rows read as a plan;
/// the same text given to Explain is explained once, not wrapped twice.
#[tokio::test]
async fn typed_explain_reads_as_a_plan() {
    use manta_app::explain::{parse_plan, run_explain, strip_explain};
    let dir = tempfile::tempdir().unwrap();
    let d = driver(&dir).await;
    let typed = "EXPLAIN QUERY PLAN SELECT * FROM users ORDER BY name;";
    let run = run_query(&d, EngineKind::Sqlite, AccessMode::ReadOnly, "main", typed)
        .await
        .unwrap();
    let plan = parse_plan(EngineKind::Sqlite, &run.result).unwrap();
    assert!(plan.rows().iter().any(|r| r.node.op == "SCAN"));

    let (statement, analyze) = strip_explain(typed).unwrap();
    assert!(!analyze);
    let plan = run_explain(
        &d,
        EngineKind::Sqlite,
        AccessMode::ReadOnly,
        "main",
        statement,
        false,
    )
    .await
    .unwrap();
    assert!(plan.rows().iter().any(|r| r.node.op == "SCAN"));
}

#[tokio::test]
async fn run_script_policy_atomicity_and_read_vs_write_paths() {
    use manta_app::query::{
        run_script, run_target_text, script_has_explicit_tx, script_has_non_tx_statement,
    };

    let dir = tempfile::tempdir().unwrap();
    let d = driver(&dir).await;

    // 1. ReadOnly blocks mixed script BEFORE executing statement #1.
    let mixed = vec![
        "SELECT 1".to_string(),
        "DELETE FROM users WHERE id = 1".to_string(),
    ];
    let err = run_script(&d, EngineKind::Sqlite, AccessMode::ReadOnly, "main", &mixed)
        .await
        .unwrap_err();
    assert!(matches!(err, MantaError::ReadOnlyBlocked(_)), "{err:?}");
    assert_eq!(name_of(&d, 1).await, Value::Text("u1".into()));

    // 2. SessionSwitch in statement #2 blocks BEFORE executing statement #1.
    let switch = vec![
        "UPDATE users SET name = 'changed' WHERE id = 1".to_string(),
        "USE other_db".to_string(),
    ];
    let err = run_script(
        &d,
        EngineKind::Sqlite,
        AccessMode::AutoApprove,
        "main",
        &switch,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, MantaError::SessionSwitchBlocked(_)), "{err:?}");
    assert_eq!(name_of(&d, 1).await, Value::Text("u1".into()));

    // 3. All-read script runs via execute_read, returns last SELECT, keeps export_sql.
    let reads = vec![
        "SELECT id FROM users WHERE id = 1".to_string(),
        "SELECT id, name FROM users WHERE id <= 2 ORDER BY id".to_string(),
    ];
    let out = run_script(&d, EngineKind::Sqlite, AccessMode::ReadOnly, "main", &reads)
        .await
        .unwrap();
    assert!(!out.write);
    assert_eq!(out.statements_executed, 2);
    assert_eq!(out.last_result.as_ref().unwrap().rows.len(), 2);
    assert_eq!(out.export_sql.as_deref(), Some(reads[1].as_str()));
    assert_eq!(out.outcomes.len(), 2);
    assert_eq!(out.outcomes[0].outcome.index, 1);
    assert_eq!(out.outcomes[0].outcome.result.as_ref().unwrap().rows.len(), 1);
    assert_eq!(out.outcomes[0].export_sql.as_deref(), Some(reads[0].as_str()));
    assert_eq!(out.outcomes[1].outcome.index, 2);
    assert_eq!(out.outcomes[1].outcome.result.as_ref().unwrap().rows.len(), 2);
    assert_eq!(out.outcomes[1].export_sql.as_deref(), Some(reads[1].as_str()));

    // 4. Write + trailing SELECT runs via execute_script atomically and disables export_sql.
    let write_then_read = vec![
        "UPDATE users SET name = 'alice' WHERE id = 1".to_string(),
        "SELECT name FROM users WHERE id = 1".to_string(),
    ];
    let out = run_script(
        &d,
        EngineKind::Sqlite,
        AccessMode::ApprovalRequired,
        "main",
        &write_then_read,
    )
    .await
    .unwrap();
    assert!(out.write);
    assert_eq!(out.statements_executed, 2);
    assert_eq!(out.total_rows_affected, 1);
    assert!(out.export_sql.is_none());
    assert_eq!(out.outcomes.len(), 2);
    assert!(out.outcomes[0].outcome.result.is_none());
    assert_eq!(out.outcomes[0].outcome.rows_affected, 1);
    assert_eq!(
        out.outcomes[1].outcome.result.as_ref().unwrap().rows[0][0],
        Value::Text("alice".into())
    );
    assert!(out.outcomes[1].export_sql.is_none());
    assert_eq!(
        out.last_result.unwrap().rows[0][0],
        Value::Text("alice".into())
    );

    // 5. Failing statement #2 rolls back statement #1.
    let failing = vec![
        "UPDATE users SET name = 'temp' WHERE id = 2".to_string(),
        "INSERT INTO nonexistent_table VALUES (1)".to_string(),
    ];
    let err = run_script(
        &d,
        EngineKind::Sqlite,
        AccessMode::AutoApprove,
        "main",
        &failing,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("#2"), "{err}");
    assert_eq!(name_of(&d, 2).await, Value::Text("u2".into()));

    // 6. Explicit tx & non-tx helpers.
    assert!(script_has_explicit_tx(
        EngineKind::Sqlite,
        &["BEGIN".into(), "SELECT 1".into(), "COMMIT".into()]
    ));
    assert!(script_has_explicit_tx(
        EngineKind::MySql,
        &["# leading comment\nBEGIN".into(), "INSERT INTO t VALUES (1)".into()]
    ));
    assert!(script_has_explicit_tx(
        EngineKind::MySql,
        &["START TRANSACTION".into()]
    ));
    assert!(!script_has_explicit_tx(
        EngineKind::Postgres,
        &["SELECT 1".into()]
    ));

    assert!(script_has_non_tx_statement(
        EngineKind::Sqlite,
        &["VACUUM".into()]
    ));
    assert!(script_has_non_tx_statement(
        EngineKind::Postgres,
        &["CREATE INDEX CONCURRENTLY idx ON users(name)".into()]
    ));
    assert!(script_has_non_tx_statement(
        EngineKind::Postgres,
        &["CREATE DATABASE foo".into()]
    ));
    assert!(!script_has_non_tx_statement(
        EngineKind::Postgres,
        &["CREATE TABLE foo (id int)".into()]
    ));
    // Column named `concurrently` or dollar-quoted text containing CONCURRENTLY must NOT disable tx wrap.
    assert!(!script_has_non_tx_statement(
        EngineKind::Postgres,
        &["INSERT INTO jobs (concurrently) VALUES (true)".into()]
    ));
    assert!(!script_has_non_tx_statement(
        EngineKind::Postgres,
        &["SELECT $$CONCURRENTLY$$".into()]
    ));

    // 7. run_target_text & resolve_run_target (multi-statement selection routes to Script).
    use manta_app::query::{RunTarget, resolve_run_target};
    let script = "SELECT 1;\nSELECT 2;";
    assert_eq!(
        run_target_text(EngineKind::Sqlite, script, "SELECT 99", 0),
        Some("SELECT 99".into())
    );
    assert_eq!(
        resolve_run_target(EngineKind::Sqlite, script, "SELECT 1; SELECT 2;", 0),
        Some(RunTarget::Script {
            raw: "SELECT 1; SELECT 2;".into(),
            statements: vec!["SELECT 1".into(), "SELECT 2".into()],
        })
    );
    assert_eq!(
        resolve_run_target(EngineKind::Sqlite, script, "SELECT 99;", 0),
        Some(RunTarget::Single("SELECT 99".into()))
    );
    assert_eq!(
        resolve_run_target(EngineKind::Sqlite, script, "-- comment only", 0),
        None
    );
    assert_eq!(
        run_target_text(EngineKind::Sqlite, script, "", 2),
        Some("SELECT 1".into())
    );
    assert_eq!(
        run_target_text(EngineKind::Sqlite, script, "  ", 12),
        Some("SELECT 2".into())
    );
    assert_eq!(
        run_target_text(EngineKind::Sqlite, "  -- only comment", "", 3),
        None
    );
}

#[test]
fn query_bottom_tab_preserves_result_across_history_and_explain_switches() {
    use manta_app::query::{QueryBottomState, QueryBottomTab};
    use manta_core::driver::{ColumnInfo, QueryResult};

    let sample_result = |tag: &str| QueryResult {
        columns: vec![ColumnInfo {
            name: "id".into(),
            data_type: "INTEGER".into(),
            nullable: false,
            is_primary_key: true,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }],
        rows: vec![vec![Value::Text(tag.into())]],
        rows_affected: 0,
        execution_time_ms: 14,
        truncated: false,
        total_count: None,
        row_ids: Vec::new(),
    };

    let mut state = QueryBottomState::default();
    assert_eq!(state.active_tab, QueryBottomTab::Results);
    assert!(state.result.is_none());
    assert!(!state.results_maximized);

    // Completing a RunQuery selects Results and stores the QueryResult.
    state.begin_query();
    state.finish_query(Some(sample_result("first")), false);
    assert_eq!(state.active_tab, QueryBottomTab::Results);
    assert_eq!(
        state.result.as_ref().unwrap().rows[0][0],
        Value::Text("first".into())
    );

    // Toggling Results -> History -> Results preserves the in-memory QueryResult.
    state.switch_tab(QueryBottomTab::History);
    assert_eq!(state.active_tab, QueryBottomTab::History);
    assert_eq!(
        state.result.as_ref().unwrap().rows[0][0],
        Value::Text("first".into())
    );

    state.switch_tab(QueryBottomTab::Results);
    assert_eq!(state.active_tab, QueryBottomTab::Results);
    assert_eq!(
        state.result.as_ref().unwrap().rows[0][0],
        Value::Text("first".into())
    );

    // Running Explain auto-selects Explain when complete, while preserving the prior QueryResult.
    state.begin_explain();
    state.finish_explain(true);
    assert_eq!(state.active_tab, QueryBottomTab::Explain);
    assert!(state.has_plan);
    assert_eq!(
        state.result.as_ref().unwrap().rows[0][0],
        Value::Text("first".into())
    );

    // Switching back from Explain to Results still shows the preserved QueryResult.
    state.switch_tab(QueryBottomTab::Results);
    assert_eq!(state.active_tab, QueryBottomTab::Results);
    assert_eq!(
        state.result.as_ref().unwrap().rows[0][0],
        Value::Text("first".into())
    );

    // Toggling History via shortcut switches to History and back to last non-history tab.
    assert!(state.toggle_history());
    assert_eq!(state.active_tab, QueryBottomTab::History);
    assert!(!state.toggle_history());
    assert_eq!(state.active_tab, QueryBottomTab::Results);

    // Running another query auto-selects Results with the new result.
    state.switch_tab(QueryBottomTab::History);
    state.begin_query();
    state.finish_query(Some(sample_result("second")), false);
    assert_eq!(state.active_tab, QueryBottomTab::Results);
    assert!(!state.has_plan);
    assert_eq!(
        state.result.as_ref().unwrap().rows[0][0],
        Value::Text("second".into())
    );

    // Maximize toggle flips results_maximized without dropping the result.
    state.toggle_maximize();
    assert!(state.results_maximized);
    assert_eq!(
        state.result.as_ref().unwrap().rows[0][0],
        Value::Text("second".into())
    );
    state.toggle_maximize();
    assert!(!state.results_maximized);
}
