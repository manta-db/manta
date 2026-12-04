//! `stream_read` for SQLite.

use std::time::Duration;

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{DriverAdapter, ReadBatch, ReadSource, SortDirection, SortSpec, Value};
use manta_drivers::sqlite::SqliteDriver;

const FOREVER: &str =
    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n";

async fn driver() -> SqliteDriver {
    let mut cfg = ConnectionConfig::new("mem", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(":memory:".into());
    let d = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();
    d.execute_write(
        "main",
        "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, b BLOB);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2500)
         INSERT INTO t SELECT i, 'row' || i, x'00ff' FROM n",
    )
    .await
    .unwrap();
    d
}

fn object(filter: Option<&str>, direction: SortDirection) -> ReadSource {
    ReadSource::Object {
        object: "t".into(),
        filter: filter.map(str::to_string),
        sort: vec![SortSpec {
            column: "id".into(),
            direction,
        }],
    }
}

/// Runs `stream_read` against a receiver that collects everything.
async fn collect(
    d: &SqliteDriver,
    source: ReadSource,
) -> (Vec<ReadBatch>, manta_core::Result<u64>) {
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let run = d.stream_read("main", source, 1000, tx);
    let recv = async {
        let mut got = Vec::new();
        while let Some(b) = rx.recv().await {
            got.push(b);
        }
        got
    };
    let (res, got) = tokio::join!(run, recv);
    (got, res)
}

fn ids(batch: &ReadBatch) -> Vec<i64> {
    match batch {
        ReadBatch::Rows(rows) => rows
            .iter()
            .map(|r| match r[0] {
                Value::Int(i) => i,
                ref v => panic!("{v:?}"),
            })
            .collect(),
        ReadBatch::Columns(_) => panic!("unexpected Columns"),
    }
}

#[tokio::test]
async fn streams_all_rows_in_batches() {
    let d = driver().await;
    let (got, res) = collect(&d, object(None, SortDirection::Asc)).await;
    assert_eq!(res.unwrap(), 2500);
    assert_eq!(got.len(), 4);
    match &got[0] {
        ReadBatch::Columns(c) => {
            let names: Vec<_> = c.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, ["id", "name", "b"]);
        }
        other => panic!("{other:?}"),
    }
    let sizes: Vec<_> = got[1..].iter().map(|b| ids(b).len()).collect();
    assert_eq!(sizes, [1000, 1000, 500]);
    let all: Vec<i64> = got[1..].iter().flat_map(ids).collect();
    assert_eq!(all, (1..=2500).collect::<Vec<_>>());
}

#[tokio::test]
async fn object_source_applies_filter_and_sort() {
    let d = driver().await;
    let (got, res) = collect(&d, object(Some("id <= 3"), SortDirection::Desc)).await;
    assert_eq!(res.unwrap(), 3);
    assert_eq!(ids(&got[1]), [3, 2, 1]);
}

#[tokio::test]
async fn query_source_rejects_writes() {
    let d = driver().await;
    let (_, res) = collect(
        &d,
        ReadSource::Query("INSERT INTO t VALUES (9999,'x',NULL)".into()),
    )
    .await;
    assert!(res.is_err());
    let r = d
        .execute_read("main", "SELECT count(*) FROM t", None)
        .await
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(2500));
}

#[tokio::test]
async fn dropped_receiver_stops_early() {
    let d = driver().await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let run = d.stream_read("main", object(None, SortDirection::Asc), 100, tx);
    let recv = async {
        assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
        assert!(matches!(rx.recv().await, Some(ReadBatch::Rows(_))));
        drop(rx);
    };
    let (res, ()) = tokio::join!(run, recv);
    let n = res.unwrap();
    assert!(n < 2500, "read everything: {n}");
    let r = d.execute_read("main", "SELECT 1", None).await.unwrap();
    assert_eq!(r.rows[0][0], Value::Int(1));
}

#[tokio::test]
async fn dropping_future_cancels_and_connection_is_usable() {
    let d = driver().await;
    let (tx, _rx) = tokio::sync::mpsc::channel(2);
    let timed_out = tokio::time::timeout(
        Duration::from_millis(100),
        d.stream_read("main", ReadSource::Query(FOREVER.into()), 1000, tx),
    )
    .await;
    assert!(timed_out.is_err());
    let r = tokio::time::timeout(
        Duration::from_secs(5),
        d.execute_read("main", "SELECT 1", None),
    )
    .await
    .expect("connection still busy after the future was dropped")
    .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(1));
    // The read-only authorizer/pragmas were restored: writes work again.
    d.execute_write("main", "INSERT INTO t VALUES (9999, 'x', NULL)")
        .await
        .unwrap();
}

#[tokio::test]
async fn zero_rows_sends_columns() {
    let d = driver().await;
    let (got, res) = collect(&d, object(Some("id < 0"), SortDirection::Asc)).await;
    assert_eq!(res.unwrap(), 0);
    assert_eq!(got.len(), 1);
    assert!(matches!(got[0], ReadBatch::Columns(_)));
}
