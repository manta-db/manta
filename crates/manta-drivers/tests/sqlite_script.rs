//! Integration tests for SQLite `DriverAdapter::execute_script`.

use std::path::Path;

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{DriverAdapter, Value};
use manta_drivers::sqlite::SqliteDriver;
use tempfile::TempDir;

async fn open(dir: &Path) -> SqliteDriver {
    let mut cfg = ConnectionConfig::new("t", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(dir.join("script.db"));
    SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .expect("connect")
}

#[tokio::test]
async fn execute_script_mixed_write_and_trailing_select_returns_rows_and_affected() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;

    let stmts = vec![
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)".into(),
        "INSERT INTO items VALUES (1, 'alpha'), (2, 'beta')".into(),
        "UPDATE items SET name = 'BETA' WHERE id = 2".into(),
        "SELECT id, name FROM items ORDER BY id".into(),
    ];
    let res = drv
        .execute_script("main", &stmts, true, Some(100))
        .await
        .unwrap();
    assert_eq!(res.statements_executed, 4);
    assert_eq!(res.total_rows_affected, 3);
    let last = res.last_result.expect("trailing SELECT rows");
    assert_eq!(last.rows.len(), 2);
    assert_eq!(last.rows[1][1], Value::Text("BETA".into()));
    assert!(!last.truncated);
}

#[tokio::test]
async fn execute_script_rolls_back_all_prior_statements_on_error() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;
    drv.execute_write(
        "main",
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    )
    .await
    .unwrap();

    let stmts = vec![
        "INSERT INTO items VALUES (1, 'ok1')".into(),
        "INSERT INTO items VALUES (2, 'ok2')".into(),
        "INSERT INTO items VALUES (1, 'dup')".into(),
        "INSERT INTO items VALUES (3, 'never')".into(),
    ];
    let err = drv
        .execute_script("main", &stmts, true, Some(100))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("Statement #3"),
        "expected statement #3 error, got: {err}"
    );
    let check = drv
        .execute_read("main", "SELECT COUNT(*) FROM items", None)
        .await
        .unwrap();
    assert_eq!(check.rows[0][0], Value::Int(0));
}

#[tokio::test]
async fn execute_script_explicit_tx_succeeds_and_unclosed_tx_is_rejected_and_rolled_back() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;
    drv.execute_write("main", "CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .await
        .unwrap();

    let ok_stmts = vec![
        "BEGIN".into(),
        "INSERT INTO t VALUES (10)".into(),
        "COMMIT".into(),
    ];
    let res = drv
        .execute_script("main", &ok_stmts, false, Some(100))
        .await
        .unwrap();
    assert_eq!(res.statements_executed, 3);

    let unclosed = vec!["BEGIN".into(), "INSERT INTO t VALUES (20)".into()];
    let err = drv
        .execute_script("main", &unclosed, false, Some(100))
        .await
        .unwrap_err();
    assert!(matches!(err, MantaError::QueryRejected(_)), "got {err:?}");

    let check = drv
        .execute_read("main", "SELECT id FROM t ORDER BY id", None)
        .await
        .unwrap();
    assert_eq!(check.rows, vec![vec![Value::Int(10)]]);
}

#[tokio::test]
async fn execute_script_respects_row_limit_truncation_on_trailing_select() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;
    let stmts = vec![
        "CREATE TABLE nums (n INTEGER)".into(),
        "INSERT INTO nums VALUES (1), (2), (3), (4), (5)".into(),
        "SELECT n FROM nums ORDER BY n".into(),
    ];
    let res = drv
        .execute_script("main", &stmts, true, Some(2))
        .await
        .unwrap();
    let last = res.last_result.expect("last result");
    assert_eq!(last.rows.len(), 2);
    assert!(last.truncated);
}
