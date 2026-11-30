//! Integration tests for SQLite `import_rows` and `import_sql`.

use std::path::Path;

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{
    DriverAdapter, ImportBatchMsg, ImportedRow, RowErrorPolicy, RowImportPlan, RowImportProgress,
    SqlChunk, SqlImportProgress, SqlStreamMsg, Value,
};
use manta_drivers::sqlite::SqliteDriver;
use tempfile::TempDir;
use tokio::sync::mpsc;

async fn open(dir: &Path) -> SqliteDriver {
    let mut cfg = ConnectionConfig::new("t", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(dir.join("import.db"));
    SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .expect("connect")
}

async fn count_rows(driver: &SqliteDriver, table: &str) -> i64 {
    let res = driver
        .execute_read("main", &format!("SELECT COUNT(*) FROM \"{table}\""), None)
        .await
        .expect("count");
    match res.rows[0][0] {
        Value::Int(n) => n,
        ref other => panic!("expected Int, got {other:?}"),
    }
}

#[tokio::test]
async fn import_rows_transactional_happy_path_and_wide_table_clamping() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;
    drv.execute_write(
        "main",
        "CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
    )
    .await
    .unwrap();

    let (tx, rx) = mpsc::channel(4);
    let (ptx, mut prx) = mpsc::channel::<RowImportProgress>(16);
    let plan = RowImportPlan {
        create_table_sql: None,
        target_table: "items".into(),
        columns: vec!["id".into(), "label".into()],
        single_transaction: true,
        on_error: RowErrorPolicy::Rollback,
    };

    let sender = tokio::spawn(async move {
        for chunk_start in (0..1250u64).step_by(300) {
            let end = (chunk_start + 300).min(1250);
            let batch = (chunk_start..end)
                .map(|i| ImportedRow {
                    row_number: i + 1,
                    values: vec![Value::Int(i as i64 + 1), Value::Text(format!("row-{i}"))],
                })
                .collect();
            tx.send(ImportBatchMsg::Batch(batch)).await.unwrap();
        }
        tx.send(ImportBatchMsg::Finish).await.unwrap();
    });

    let progress_task = tokio::spawn(async move {
        let mut total = 0u64;
        while let Some(ev) = prx.recv().await {
            total += ev.inserted;
            assert!(ev.failed.is_empty());
        }
        total
    });

    let outcome = drv.import_rows("main", plan, rx, ptx).await.unwrap();
    sender.await.unwrap();
    let reported = progress_task.await.unwrap();

    assert_eq!(outcome.inserted, 1250);
    assert_eq!(outcome.failed_count, 0);
    assert!(!outcome.rolled_back);
    assert!(outcome.fatal_error.is_none());
    assert_eq!(reported, 1250);
    assert_eq!(count_rows(&drv, "items").await, 1250);

    // Wide table (80 columns, 600 rows = 48,000 params > SQLite 32,000 cap -> must clamp cleanly).
    let cols: Vec<String> = (0..80).map(|i| format!("c{i}")).collect();
    let ddl_cols: Vec<String> = cols.iter().map(|c| format!("\"{c}\" INTEGER")).collect();
    drv.execute_write(
        "main",
        &format!("CREATE TABLE wide ({})", ddl_cols.join(", ")),
    )
    .await
    .unwrap();
    let (tx, rx) = mpsc::channel(2);
    let (ptx, mut prx) = mpsc::channel::<RowImportProgress>(16);
    let wide_plan = RowImportPlan {
        create_table_sql: None,
        target_table: "wide".into(),
        columns: cols,
        single_transaction: true,
        on_error: RowErrorPolicy::Rollback,
    };
    let rows: Vec<ImportedRow> = (0..600u64)
        .map(|r| ImportedRow {
            row_number: r + 1,
            values: vec![Value::Int(r as i64); 80],
        })
        .collect();
    tokio::spawn(async move {
        tx.send(ImportBatchMsg::Batch(rows)).await.unwrap();
        tx.send(ImportBatchMsg::Finish).await.unwrap();
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });

    let out = drv.import_rows("main", wide_plan, rx, ptx).await.unwrap();
    assert_eq!(out.inserted, 600);
    assert_eq!(count_rows(&drv, "wide").await, 600);
}

#[tokio::test]
async fn import_rows_rollback_on_error_reports_exact_row_and_leaves_zero_rows() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;
    drv.execute_write(
        "main",
        "CREATE TABLE strict_t (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    )
    .await
    .unwrap();

    let (tx, rx) = mpsc::channel(4);
    let (ptx, mut prx) = mpsc::channel::<RowImportProgress>(16);
    let plan = RowImportPlan {
        create_table_sql: None,
        target_table: "strict_t".into(),
        columns: vec!["id".into(), "name".into()],
        single_transaction: true,
        on_error: RowErrorPolicy::Rollback,
    };

    tokio::spawn(async move {
        let b1 = (1..=5).map(|i| ImportedRow {
            row_number: i,
            values: vec![Value::Int(i as i64), Value::Text(format!("ok-{i}"))],
        });
        tx.send(ImportBatchMsg::Batch(b1.collect())).await.unwrap();
        let b2 = vec![
            ImportedRow {
                row_number: 6,
                values: vec![Value::Int(6), Value::Text("ok-6".into())],
            },
            ImportedRow {
                row_number: 7,
                values: vec![Value::Int(7), Value::Null], // violates NOT NULL
            },
            ImportedRow {
                row_number: 8,
                values: vec![Value::Int(8), Value::Text("ok-8".into())],
            },
        ];
        let _ = tx.send(ImportBatchMsg::Batch(b2)).await;
        let _ = tx.send(ImportBatchMsg::Finish).await;
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });

    let out = drv.import_rows("main", plan, rx, ptx).await.unwrap();
    assert!(out.rolled_back);
    assert_eq!(out.inserted, 0);
    let fatal = out.fatal_error.expect("fatal error expected");
    assert_eq!(fatal.row_number, 7);
    assert_eq!(count_rows(&drv, "strict_t").await, 0);
}

#[tokio::test]
async fn import_rows_skip_failed_rows_transactional_and_non_transactional() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;

    for (idx, single_tx) in [(0, true), (1, false)] {
        let table = format!("skip_t_{idx}");
        drv.execute_write(
            "main",
            &format!("CREATE TABLE {table} (id INTEGER PRIMARY KEY, name TEXT NOT NULL)"),
        )
        .await
        .unwrap();

        let (tx, rx) = mpsc::channel(4);
        let (ptx, mut prx) = mpsc::channel::<RowImportProgress>(16);
        let plan = RowImportPlan {
            create_table_sql: None,
            target_table: table.clone(),
            columns: vec!["id".into(), "name".into()],
            single_transaction: single_tx,
            on_error: RowErrorPolicy::Skip,
        };
        tokio::spawn(async move {
            let batch = vec![
                ImportedRow {
                    row_number: 1,
                    values: vec![Value::Int(1), Value::Text("a".into())],
                },
                ImportedRow {
                    row_number: 2,
                    values: vec![Value::Int(1), Value::Text("dup".into())],
                },
                ImportedRow {
                    row_number: 3,
                    values: vec![Value::Int(2), Value::Text("b".into())],
                },
                ImportedRow {
                    row_number: 4,
                    values: vec![Value::Int(3), Value::Null],
                },
                ImportedRow {
                    row_number: 5,
                    values: vec![Value::Int(4), Value::Text("c".into())],
                },
            ];
            tx.send(ImportBatchMsg::Batch(batch)).await.unwrap();
            tx.send(ImportBatchMsg::Finish).await.unwrap();
        });
        let collect = tokio::spawn(async move {
            let mut failed_nums = Vec::new();
            while let Some(ev) = prx.recv().await {
                for f in ev.failed {
                    failed_nums.push(f.row_number);
                }
            }
            failed_nums
        });

        let out = drv.import_rows("main", plan, rx, ptx).await.unwrap();
        let failed_nums = collect.await.unwrap();
        assert_eq!(out.inserted, 3, "single_tx={single_tx}");
        assert_eq!(out.failed_count, 2, "single_tx={single_tx}");
        assert!(!out.rolled_back);
        assert!(out.fatal_error.is_none());
        assert_eq!(failed_nums, vec![2, 4]);
        assert_eq!(count_rows(&drv, &table).await, 3);
    }
}

#[tokio::test]
async fn import_rows_new_table_create_and_rollback() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;

    // 1. Failing new table import rolls back CREATE TABLE too.
    let (tx, rx) = mpsc::channel(2);
    let (ptx, mut prx) = mpsc::channel::<RowImportProgress>(8);
    let plan = RowImportPlan {
        create_table_sql: Some(
            "CREATE TABLE \"brand_new\" (\"id\" INTEGER PRIMARY KEY, \"v\" TEXT NOT NULL)".into(),
        ),
        target_table: "brand_new".into(),
        columns: vec!["id".into(), "v".into()],
        single_transaction: true,
        on_error: RowErrorPolicy::Rollback,
    };
    tokio::spawn(async move {
        tx.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Int(1), Value::Text("ok".into())],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(2), Value::Null],
            },
        ]))
        .await
        .unwrap();
        let _ = tx.send(ImportBatchMsg::Finish).await;
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });

    let out = drv.import_rows("main", plan, rx, ptx).await.unwrap();
    assert!(out.rolled_back);
    let schema = drv.get_schema("main", None).await.unwrap();
    assert!(!schema.objects.iter().any(|o| o.name == "brand_new"));

    // 2. Successful new table import creates table and commits rows.
    let (tx, rx) = mpsc::channel(2);
    let (ptx, mut prx) = mpsc::channel::<RowImportProgress>(8);
    let plan_ok = RowImportPlan {
        create_table_sql: Some(
            "CREATE TABLE \"brand_new\" (\"id\" INTEGER PRIMARY KEY, \"v\" TEXT NOT NULL)".into(),
        ),
        target_table: "brand_new".into(),
        columns: vec!["id".into(), "v".into()],
        single_transaction: true,
        on_error: RowErrorPolicy::Rollback,
    };
    tokio::spawn(async move {
        tx.send(ImportBatchMsg::Batch(vec![ImportedRow {
            row_number: 1,
            values: vec![Value::Int(1), Value::Text("hello".into())],
        }]))
        .await
        .unwrap();
        tx.send(ImportBatchMsg::Finish).await.unwrap();
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });

    let out = drv.import_rows("main", plan_ok, rx, ptx).await.unwrap();
    assert_eq!(out.inserted, 1);
    assert_eq!(count_rows(&drv, "brand_new").await, 1);
}

#[tokio::test]
async fn import_rows_stop_keep_commits_prior_rows_and_stops_at_error() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;
    drv.execute_write(
        "main",
        "CREATE TABLE keep_t (id INTEGER PRIMARY KEY, v TEXT NOT NULL)",
    )
    .await
    .unwrap();

    let (tx, rx) = mpsc::channel(2);
    let (ptx, mut prx) = mpsc::channel::<RowImportProgress>(8);
    let plan = RowImportPlan {
        create_table_sql: None,
        target_table: "keep_t".into(),
        columns: vec!["id".into(), "v".into()],
        single_transaction: false,
        on_error: RowErrorPolicy::StopKeep,
    };
    tokio::spawn(async move {
        tx.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Int(1), Value::Text("a".into())],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(2), Value::Text("b".into())],
            },
            ImportedRow {
                row_number: 3,
                values: vec![Value::Int(3), Value::Null],
            },
            ImportedRow {
                row_number: 4,
                values: vec![Value::Int(4), Value::Text("d".into())],
            },
        ]))
        .await
        .unwrap();
        let _ = tx.send(ImportBatchMsg::Finish).await;
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });

    let out = drv.import_rows("main", plan, rx, ptx).await.unwrap();
    assert!(!out.rolled_back);
    assert_eq!(out.inserted, 2);
    assert_eq!(out.fatal_error.unwrap().row_number, 3);
    assert_eq!(count_rows(&drv, "keep_t").await, 2);
}

#[tokio::test]
async fn import_rows_cancelled_stream_rolls_back() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;
    drv.execute_write("main", "CREATE TABLE cancel_t (id INTEGER PRIMARY KEY)")
        .await
        .unwrap();

    let (tx, rx) = mpsc::channel(2);
    let (ptx, mut prx) = mpsc::channel::<RowImportProgress>(8);
    let plan = RowImportPlan {
        create_table_sql: None,
        target_table: "cancel_t".into(),
        columns: vec!["id".into()],
        single_transaction: true,
        on_error: RowErrorPolicy::Rollback,
    };
    tokio::spawn(async move {
        tx.send(ImportBatchMsg::Batch(vec![ImportedRow {
            row_number: 1,
            values: vec![Value::Int(1)],
        }]))
        .await
        .unwrap();
        // Drop without sending Finish -> cancel!
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });

    let err = drv.import_rows("main", plan, rx, ptx).await.unwrap_err();
    assert!(matches!(err, MantaError::Cancelled), "got {err:?}");
    assert_eq!(count_rows(&drv, "cancel_t").await, 0);
}

#[tokio::test]
async fn import_sql_runs_statements_and_handles_tx_and_continue_on_error() {
    let dir = TempDir::new().unwrap();
    let drv = open(dir.path()).await;

    // 1. Transactional rollback on error
    let (tx, rx) = mpsc::channel(4);
    let (ptx, mut prx) = mpsc::channel::<SqlImportProgress>(8);
    tokio::spawn(async move {
        tx.send(SqlStreamMsg::Statement(SqlChunk {
            index: 1,
            line: 1,
            sql: "CREATE TABLE s1 (id INTEGER PRIMARY KEY)".into(),
        }))
        .await
        .unwrap();
        tx.send(SqlStreamMsg::Statement(SqlChunk {
            index: 2,
            line: 2,
            sql: "INSERT INTO s1 VALUES (1)".into(),
        }))
        .await
        .unwrap();
        let _ = tx
            .send(SqlStreamMsg::Statement(SqlChunk {
                index: 3,
                line: 3,
                sql: "INSERT INTO s1 VALUES (1)".into(), // dup PK
            }))
            .await;
        let _ = tx.send(SqlStreamMsg::Finish).await;
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });

    let out = drv.import_sql("main", true, false, rx, ptx).await.unwrap();
    assert!(out.rolled_back);
    assert_eq!(out.fatal_error.unwrap().index, 3);
    assert!(drv.get_schema("main", None).await.unwrap().objects.is_empty());

    // 2. Continue on error (non-transactional)
    let (tx, rx) = mpsc::channel(4);
    let (ptx, mut prx) = mpsc::channel::<SqlImportProgress>(8);
    tokio::spawn(async move {
        for chunk in [
            SqlChunk {
                index: 1,
                line: 1,
                sql: "CREATE TABLE s2 (id INTEGER PRIMARY KEY)".into(),
            },
            SqlChunk {
                index: 2,
                line: 2,
                sql: "INSERT INTO s2 VALUES (1)".into(),
            },
            SqlChunk {
                index: 3,
                line: 3,
                sql: "INSERT INTO s2 VALUES (1)".into(),
            },
            SqlChunk {
                index: 4,
                line: 4,
                sql: "INSERT INTO s2 VALUES (2)".into(),
            },
        ] {
            tx.send(SqlStreamMsg::Statement(chunk)).await.unwrap();
        }
        tx.send(SqlStreamMsg::Finish).await.unwrap();
    });
    let errs = tokio::spawn(async move {
        let mut list = Vec::new();
        while let Some(ev) = prx.recv().await {
            if let Some(f) = ev.failed {
                list.push(f.index);
            }
        }
        list
    });

    let out = drv.import_sql("main", false, true, rx, ptx).await.unwrap();
    assert_eq!(out.executed, 3);
    assert_eq!(out.failed_count, 1);
    assert!(!out.rolled_back);
    assert!(out.fatal_error.is_none());
    assert_eq!(errs.await.unwrap(), vec![3]);
    assert_eq!(count_rows(&drv, "s2").await, 2);

    // 3. Script leaving BEGIN open is rolled back on exit so connection stays clean.
    let (tx, rx) = mpsc::channel(2);
    let (ptx, mut prx) = mpsc::channel(4);
    tokio::spawn(async move {
        tx.send(SqlStreamMsg::Statement(SqlChunk {
            index: 1,
            line: 1,
            sql: "BEGIN".into(),
        }))
        .await
        .unwrap();
        tx.send(SqlStreamMsg::Statement(SqlChunk {
            index: 2,
            line: 2,
            sql: "INSERT INTO s2 VALUES (99)".into(),
        }))
        .await
        .unwrap();
        tx.send(SqlStreamMsg::Finish).await.unwrap();
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });

    let err = drv.import_sql("main", false, false, rx, ptx).await.unwrap_err();
    assert!(matches!(err, MantaError::QueryRejected(_)), "got {err:?}");
    assert_eq!(count_rows(&drv, "s2").await, 2);
}
