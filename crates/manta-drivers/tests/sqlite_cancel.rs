//! Cancellation by dropping the future (SQLite).

use std::time::{Duration, Instant};

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{DriverAdapter, Value};
use manta_drivers::sqlite::SqliteDriver;

const FOREVER: &str =
    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n";

async fn driver() -> SqliteDriver {
    let mut cfg = ConnectionConfig::new("mem", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(":memory:".into());
    SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap()
}

#[tokio::test]
async fn dropping_a_long_read_aborts_it_and_the_connection_is_usable() {
    let d = driver().await;
    let timed_out = tokio::time::timeout(
        Duration::from_millis(100),
        d.execute_read("main", FOREVER, None),
    )
    .await;
    assert!(timed_out.is_err());
    let start = Instant::now();
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        d.execute_read("main", "SELECT 1", None),
    )
    .await
    .expect("connection still busy after the future was dropped")
    .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(1));
    assert!(start.elapsed() < Duration::from_secs(5));
    // A following (moderately long) query is not interrupted by the earlier cancel.
    let r = d
        .execute_read(
            "main",
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300000) SELECT count(*) FROM n",
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(300000));
    // The read-only authorizer/pragmas were restored: writes work again.
    d.execute_write("main", "CREATE TABLE t (id int); INSERT INTO t VALUES (1)")
        .await
        .unwrap();
}

#[tokio::test]
async fn dropping_a_write_rolls_it_back() {
    let d = driver().await;
    d.execute_write("main", "CREATE TABLE t (id int)")
        .await
        .unwrap();
    let batch = format!(
        "BEGIN; INSERT INTO t VALUES (1); INSERT INTO t {}",
        FOREVER.replace("count(*)", "i")
    );
    let timed_out =
        tokio::time::timeout(Duration::from_millis(100), d.execute_write("main", &batch)).await;
    assert!(timed_out.is_err());
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        d.execute_read("main", "SELECT count(*) FROM t", None),
    )
    .await
    .expect("connection still busy")
    .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(0));
}
