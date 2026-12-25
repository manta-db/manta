//! End-to-end streaming Import Data & Import SQL tests on SQLite.

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use flate2::Compression;
use flate2::write::GzEncoder;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{ColumnInfo, DriverAdapter, RowErrorPolicy, Value};
use manta_app::export::Delimiter;
use manta_app::import::infer::{build_create_table_sql, infer_columns};
use manta_app::import::run::{
    DataImportRequest, ImportProgress, ImportSuccessKind, SqlImportRequest, run_data_import,
    run_sql_import,
};
use manta_app::import::tabular::sample_file;
use manta_app::import::{CsvImportOptions, DataFormat};
use manta_drivers::sqlite::SqliteDriver;
use tempfile::TempDir;

async fn open_sqlite(dir: &std::path::Path) -> Arc<dyn DriverAdapter> {
    let mut cfg = ConnectionConfig::new("t", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(dir.join("e2e.db"));
    Arc::new(
        SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
            .await
            .unwrap(),
    )
}

fn col(name: &str, ty: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        data_type: ty.into(),
        nullable: true,
        is_primary_key: false,
        default_value: None,
        is_auto_generated: false,
        origin: None,
        is_generated: false,
        on_update_expr: None,
        enum_values: Vec::new(),
    }
}

#[tokio::test]
async fn e2e_import_20k_csv_into_new_sqlite_table() {
    let dir = TempDir::new().unwrap();
    let drv = open_sqlite(dir.path()).await;

    let csv_path = dir.path().join("big.csv");
    {
        let mut f = std::fs::File::create(&csv_path).unwrap();
        writeln!(f, "id,name,amount").unwrap();
        for i in 1..=20_000 {
            writeln!(f, "{i},user_{i},{}.50", i % 100).unwrap();
        }
    }
    let size = std::fs::metadata(&csv_path).unwrap().len();
    let opts = CsvImportOptions::default();
    let sample = sample_file(&csv_path, DataFormat::Csv, opts, 200).unwrap();
    let inferred = infer_columns(EngineKind::Sqlite, &sample);
    let ddl = build_create_table_sql(EngineKind::Sqlite, None, "big_users", &inferred);
    let mapped: Vec<(usize, ColumnInfo)> = inferred
        .iter()
        .enumerate()
        .map(|(i, c)| (i, col(&c.name, &c.data_type)))
        .collect();

    let progress = ImportProgress::new(size);
    let out = run_data_import(
        drv.clone(),
        AccessMode::ApprovalRequired,
        "main".into(),
        DataImportRequest {
            path: csv_path,
            file_name: "big.csv".into(),
            format: DataFormat::Csv,
            csv_opts: opts,
            source_columns: sample.columns,
            create_table_sql: Some(ddl),
            target_table: "big_users".into(),
            mapped_columns: mapped,
            document_raw_mode: false,
            single_transaction: true,
            on_error: RowErrorPolicy::Rollback,
        },
        progress.clone(),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap();

    match out.kind {
        ImportSuccessKind::Rows {
            inserted,
            failed,
            created_table,
            ..
        } => {
            assert_eq!(inserted, 20_000);
            assert_eq!(failed, 0);
            assert!(created_table);
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(progress.bytes_read.load(Ordering::Relaxed), size);

    let res = drv
        .execute_read("main", "SELECT COUNT(*) FROM big_users", None)
        .await
        .unwrap();
    assert_eq!(res.rows[0][0], Value::Int(20_000));
}

#[tokio::test]
async fn e2e_import_csv_with_ragged_and_bad_rows_skip_exports_failed_csv() {
    let dir = TempDir::new().unwrap();
    let drv = open_sqlite(dir.path()).await;
    drv.execute_write(
        "main",
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    )
    .await
    .unwrap();

    let csv_path = dir.path().join("mixed.csv");
    std::fs::write(
        &csv_path,
        "id,name\n1,alice\nbad_int,bob\n2\n1,dup_alice\n3,charlie\n",
    )
    .unwrap();
    let size = std::fs::metadata(&csv_path).unwrap().len();
    let opts = CsvImportOptions {
        delimiter: Delimiter::Comma,
        has_header: true,
        null_empty: true,
        trim: false,
    };
    let out = run_data_import(
        drv.clone(),
        AccessMode::AutoApprove,
        "main".into(),
        DataImportRequest {
            path: csv_path,
            file_name: "mixed.csv".into(),
            format: DataFormat::Csv,
            csv_opts: opts,
            source_columns: vec!["id".into(), "name".into()],
            create_table_sql: None,
            target_table: "users".into(),
            mapped_columns: vec![(0, col("id", "INTEGER")), (1, col("name", "TEXT"))],
            document_raw_mode: false,
            single_transaction: true,
            on_error: RowErrorPolicy::Skip,
        },
        ImportProgress::new(size),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap();

    let (inserted, failed, failed_file) = match out.kind {
        ImportSuccessKind::Rows {
            inserted,
            failed,
            failed_file,
            ..
        } => (inserted, failed, failed_file.expect("failed csv")),
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(inserted, 2);
    assert_eq!(failed, 3);

    let saved = dir.path().join("failed_out.csv");
    failed_file.save_to(&saved).unwrap();
    let content = std::fs::read_to_string(&saved).unwrap();
    assert!(content.contains("_import_error"), "{content}");
    assert!(content.contains("bad_int"), "{content}");
    assert!(content.contains("dup_alice"), "{content}");

    let temp_path = failed_file.path().to_path_buf();
    assert!(temp_path.exists());
    drop(failed_file);
    assert!(!temp_path.exists());
}

#[tokio::test]
async fn e2e_import_sql_gz_into_sqlite_and_blocks_attach() {
    let dir = TempDir::new().unwrap();
    let drv = open_sqlite(dir.path()).await;

    let gz_path = dir.path().join("seed.sql.gz");
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(
        b"CREATE TABLE t (id INTEGER PRIMARY KEY, label TEXT);\nINSERT INTO t VALUES (1, 'a;b');\nINSERT INTO t VALUES (2, 'ok');\n",
    )
    .unwrap();
    std::fs::write(&gz_path, enc.finish().unwrap()).unwrap();
    let size = std::fs::metadata(&gz_path).unwrap().len();

    let out = run_sql_import(
        drv.clone(),
        AccessMode::ApprovalRequired,
        "main".into(),
        SqlImportRequest {
            path: gz_path,
            file_name: "seed.sql.gz".into(),
            gzip: true,
            engine: EngineKind::Sqlite,
            single_transaction: true,
            continue_on_error: false,
        },
        ImportProgress::new(size),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap();
    match out.kind {
        ImportSuccessKind::Sql {
            executed, failed, ..
        } => {
            assert_eq!(executed, 3);
            assert_eq!(failed, 0);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // ATTACH DATABASE must be rejected before executing.
    let bad_sql = dir.path().join("bad.sql");
    std::fs::write(&bad_sql, "ATTACH DATABASE '/tmp/x.db' AS other;\n").unwrap();
    let err = run_sql_import(
        drv.clone(),
        AccessMode::ApprovalRequired,
        "main".into(),
        SqlImportRequest {
            path: bad_sql,
            file_name: "bad.sql".into(),
            gzip: false,
            engine: EngineKind::Sqlite,
            single_transaction: false,
            continue_on_error: false,
        },
        ImportProgress::new(40),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap_err();
    assert!(!err.cancelled);
    assert!(err.reason.to_ascii_lowercase().contains("attach"), "{err:?}");
}

#[tokio::test]
async fn e2e_import_blocked_on_readonly() {
    let dir = TempDir::new().unwrap();
    let drv = open_sqlite(dir.path()).await;
    let p = dir.path().join("x.csv");
    std::fs::write(&p, "a\n1\n").unwrap();

    let err = run_data_import(
        drv.clone(),
        AccessMode::ReadOnly,
        "main".into(),
        DataImportRequest {
            path: p.clone(),
            file_name: "x.csv".into(),
            format: DataFormat::Csv,
            csv_opts: CsvImportOptions::default(),
            source_columns: vec!["a".into()],
            create_table_sql: None,
            target_table: "t".into(),
            mapped_columns: vec![(0, col("a", "INTEGER"))],
            document_raw_mode: false,
            single_transaction: true,
            on_error: RowErrorPolicy::Rollback,
        },
        ImportProgress::new(4),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap_err();
    assert!(err.reason.to_ascii_lowercase().contains("read-only"));

    let sql_p = dir.path().join("x.sql");
    std::fs::write(&sql_p, "SELECT 1;\n").unwrap();
    let err = run_sql_import(
        drv,
        AccessMode::ReadOnly,
        "main".into(),
        SqlImportRequest {
            path: sql_p,
            file_name: "x.sql".into(),
            gzip: false,
            engine: EngineKind::Sqlite,
            single_transaction: false,
            continue_on_error: false,
        },
        ImportProgress::new(10),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap_err();
    assert!(err.reason.to_ascii_lowercase().contains("read-only"));
}

#[tokio::test]
async fn e2e_skip_past_4000_rows_preserves_original_raw_fields_in_failed_csv() {
    let dir = TempDir::new().unwrap();
    let drv = open_sqlite(dir.path()).await;
    drv.execute_write(
        "main",
        "CREATE TABLE big_skip (id INTEGER PRIMARY KEY, label TEXT NOT NULL)",
    )
    .await
    .unwrap();

    let csv_path = dir.path().join("big_skip.csv");
    {
        let mut f = std::fs::File::create(&csv_path).unwrap();
        writeln!(f, "id,label").unwrap();
        for i in 1..=4_500 {
            if i == 4_200 {
                // Duplicate PK=1 well past 3,000 rows so inflight eviction is exercised.
                writeln!(f, "1,late_dup_sentinel").unwrap();
            } else {
                writeln!(f, "{i},ok_{i}").unwrap();
            }
        }
    }
    let size = std::fs::metadata(&csv_path).unwrap().len();
    let out = run_data_import(
        drv.clone(),
        AccessMode::AutoApprove,
        "main".into(),
        DataImportRequest {
            path: csv_path,
            file_name: "big_skip.csv".into(),
            format: DataFormat::Csv,
            csv_opts: CsvImportOptions::default(),
            source_columns: vec!["id".into(), "label".into()],
            create_table_sql: None,
            target_table: "big_skip".into(),
            mapped_columns: vec![(0, col("id", "INTEGER")), (1, col("label", "TEXT"))],
            document_raw_mode: false,
            single_transaction: true,
            on_error: RowErrorPolicy::Skip,
        },
        ImportProgress::new(size),
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap();

    let failed_file = match out.kind {
        ImportSuccessKind::Rows {
            inserted,
            failed,
            failed_file,
            ..
        } => {
            assert_eq!(inserted, 4_499);
            assert_eq!(failed, 1);
            failed_file.expect("failed csv")
        }
        other => panic!("unexpected: {other:?}"),
    };
    let saved = dir.path().join("late_failed.csv");
    failed_file.save_to(&saved).unwrap();
    let content = std::fs::read_to_string(&saved).unwrap();
    assert!(
        content.contains("late_dup_sentinel"),
        "expected raw fields preserved after 4000 rows, got:\n{content}"
    );
}
