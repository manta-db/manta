//! The Query editor's execution path against a real SQLite file, without the GPUI view:
//! every run goes through the shared execution policy.

use manta_app::query::{QUERY_ROW_LIMIT, completion_names, completions, run_query, run_text};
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
    let titles: Vec<String> = plan.rows().iter().map(|r| r.node.title.clone()).collect();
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
    assert!(plan.rows().iter().any(|r| r.node.title.starts_with("SCAN")));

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
    assert!(plan.rows().iter().any(|r| r.node.title.starts_with("SCAN")));
}
