//! Integration tests for the embedded DuckDB driver.

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, DriverAdapter, ImportBatchMsg, ImportedRow, PageRequest, ReadBatch, ReadSource,
    RoutineInfo, RoutineKind, RowDelete, RowErrorPolicy, RowImportPlan, RowInsert, RowMutation,
    SortDirection, SortSpec, SqlChunk, SqlStreamMsg, Value,
};
use manta_drivers::duckdb::DuckDbDriver;
use tempfile::TempDir;
use tokio::sync::mpsc;

async fn open(dir: &TempDir) -> DuckDbDriver {
    let mut cfg = ConnectionConfig::new("t", EngineKind::DuckDb, EnvTag::Local);
    cfg.file_path = Some(dir.path().join("t.duckdb"));
    let d = DuckDbDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .expect("connect");
    d.execute_script(
        "main",
        &[
            "CREATE TABLE customers (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL UNIQUE)".into(),
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers(id), \
             status VARCHAR DEFAULT 'new', total DECIMAL(10,2), placed DATE, placed_at TIMESTAMP, \
             tags VARCHAR[], meta STRUCT(a INTEGER, b VARCHAR), big HUGEINT)"
                .into(),
            "CREATE INDEX orders_status ON orders(status)".into(),
            "CREATE VIEW paid AS SELECT * FROM orders WHERE status = 'paid'".into(),
            "INSERT INTO customers VALUES (1, 'Ann'), (2, 'Bob')".into(),
            "INSERT INTO orders VALUES \
             (1, 1, 'paid', 12.50, DATE '2024-03-01', TIMESTAMP '2024-03-01 09:30:00', ['x','y'], {'a': 1, 'b': 'q'}, 170141183460469231731687303715884105727), \
             (2, 2, 'new', 3.00, NULL, NULL, [], NULL, 1), \
             (3, 1, 'paid', 7.25, NULL, NULL, NULL, NULL, NULL)"
                .into(),
        ],
        true,
        None,
    )
    .await
    .expect("seed");
    d
}

fn page(object: &str, sort: Vec<SortSpec>, filter: Option<&str>) -> PageRequest {
    PageRequest {
        object: object.into(),
        limit: 100,
        offset: 0,
        sort,
        filter: filter.map(str::to_string),
        include_row_id: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn schema_lists_tables_views_keys_and_indexes() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;
    assert_eq!(d.list_databases().await.unwrap(), ["main"]);

    let schema = d.get_schema("main", None).await.unwrap();
    let names: Vec<_> = schema
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o.kind.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("customers", "table"),
            ("orders", "table"),
            ("paid", "view")
        ]
    );

    let orders = d.get_schema("main", Some("ORDERS")).await.unwrap().objects;
    let orders = &orders[0];
    let id = &orders.columns[0];
    assert!(id.is_primary_key && !id.nullable);
    assert_eq!(orders.columns[2].default_value.as_deref(), Some("'new'"));
    assert_eq!(orders.columns[3].data_type, "DECIMAL(10,2)");
    assert_eq!(orders.foreign_keys.len(), 1);
    assert_eq!(orders.foreign_keys[0].columns, ["customer_id"]);
    assert_eq!(orders.foreign_keys[0].referenced_table, "customers");
    assert_eq!(orders.foreign_keys[0].referenced_columns, ["id"]);
    assert!(
        orders
            .indexes
            .iter()
            .any(|i| i.is_primary && i.columns == ["id"])
    );
    assert!(orders.indexes.iter().any(|i| i.name == "orders_status"));

    let refs = d.referencing_keys("main", "customers").await.unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].table, "orders");
    assert_eq!(refs[0].columns, ["customer_id"]);

    assert!(d.get_schema("main", Some("nope")).await.is_err());
}

#[tokio::test]
async fn pages_sort_filter_and_map_types() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;
    let sort = vec![
        SortSpec {
            column: "status".into(),
            direction: SortDirection::Desc,
        },
        SortSpec {
            column: "total".into(),
            direction: SortDirection::Asc,
        },
    ];
    let res = d
        .fetch_page("main", page("orders", sort, None))
        .await
        .unwrap();
    assert_eq!(res.total_count, Some(3));
    assert!(res.row_ids.is_empty());
    // status DESC, then total ASC: paid 7.25 (id 3), paid 12.50 (id 1), new (id 2).
    let ids: Vec<_> = res.rows.iter().map(|r| r[0].clone()).collect();
    assert_eq!(ids, [Value::Int(3), Value::Int(1), Value::Int(2)]);
    assert_eq!(res.columns[0].name, "id");

    let row = &res.rows[1];
    assert_eq!(row[3], Value::Text("12.50".into()));
    assert_eq!(row[4], Value::Text("2024-03-01".into()));
    assert_eq!(row[5], Value::Text("2024-03-01 09:30:00".into()));
    assert_eq!(row[6], Value::Json(serde_json::json!(["x", "y"])));
    assert_eq!(row[7], Value::Json(serde_json::json!({"a": 1, "b": "q"})));
    assert_eq!(
        row[8],
        Value::Text("170141183460469231731687303715884105727".into())
    );
    assert_eq!(res.rows[2][8], Value::Int(1));

    let filtered = d
        .fetch_page("main", page("orders", vec![], Some("status = 'new'")))
        .await
        .unwrap();
    assert_eq!(filtered.total_count, Some(1));
    assert_eq!(filtered.rows[0][0], Value::Int(2));
}

#[tokio::test]
async fn reads_are_read_only_and_cannot_touch_other_files() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;
    let res = d
        .execute_read("main", "SELECT id FROM orders ORDER BY id", Some(2))
        .await
        .unwrap();
    assert_eq!(res.rows.len(), 2);
    assert!(res.truncated);

    let write = d
        .execute_read("main", "DELETE FROM orders", None)
        .await
        .unwrap_err();
    assert!(write.to_string().contains("read-only"), "{write}");

    let secret = dir.path().join("secret.txt");
    std::fs::write(&secret, "x").unwrap();
    let sql = format!("SELECT * FROM read_text('{}')", secret.display());
    let err = d.execute_read("main", &sql, None).await.unwrap_err();
    assert!(err.to_string().contains("disabled"), "{err}");

    // The connection is still usable after both rejections.
    let count = d
        .execute_read("main", "SELECT count(*) FROM orders", None)
        .await
        .unwrap();
    assert_eq!(count.rows[0][0], Value::Int(3));
}

#[tokio::test]
async fn writes_mutations_and_stream() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;
    let w = d
        .execute_write("main", "UPDATE orders SET status = 'void' WHERE id = 2")
        .await
        .unwrap();
    assert_eq!(w.rows_affected, 1);
    let open_tx = d
        .execute_write("main", "BEGIN TRANSACTION")
        .await
        .unwrap_err();
    assert!(matches!(open_tx, MantaError::QueryRejected(_)));

    let affected = d
        .apply_mutations(
            "main",
            "customers",
            &[
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("id".into(), Value::Int(3)),
                        ("name".into(), Value::Text("Cy".into())),
                    ],
                }),
                // DuckDB refuses to update a unique column of a row a foreign key references,
                // so edit the new, unreferenced row.
                RowMutation::Update(CellEdit {
                    primary_key: vec![("id".into(), Value::Int(3))],
                    column: "name".into(),
                    new_value: Value::Text("Cyd".into()),
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
                }),
            ],
        )
        .await
        .unwrap();
    assert_eq!(affected, 2);

    // A failing mutation rolls back the whole set.
    let dup = d
        .apply_mutations(
            "main",
            "customers",
            &[
                RowMutation::Delete(RowDelete {
                    primary_key: vec![("id".into(), Value::Int(3))],
                    limit_one: false,
                }),
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("id".into(), Value::Int(1)),
                        ("name".into(), Value::Text("again".into())),
                    ],
                }),
            ],
        )
        .await;
    assert!(dup.is_err());
    let names = d
        .execute_read("main", "SELECT name FROM customers ORDER BY id", None)
        .await
        .unwrap();
    assert_eq!(
        names.rows,
        [["Ann"], ["Bob"], ["Cyd"]].map(|[n]| vec![Value::Text(n.into())])
    );

    let (tx, mut rx) = mpsc::channel(8);
    let source = ReadSource::Object {
        object: "orders".into(),
        filter: None,
        sort: vec![],
    };
    let sent = d.stream_read("main", source, 2, tx).await.unwrap();
    assert_eq!(sent, 3);
    let mut batches = Vec::new();
    while let Some(b) = rx.recv().await {
        batches.push(b);
    }
    assert!(matches!(&batches[0], ReadBatch::Columns(c) if c.len() == 9));
    assert!(matches!(&batches[1], ReadBatch::Rows(r) if r.len() == 2));
    assert!(matches!(&batches[2], ReadBatch::Rows(r) if r.len() == 1));
}

fn rows(range: std::ops::Range<i64>, bad: i64) -> Vec<ImportedRow> {
    range
        .map(|i| ImportedRow {
            row_number: i as u64,
            // Row `bad` reuses id 1 and breaks the primary key.
            values: vec![
                Value::Int(if i == bad { 1 } else { i }),
                Value::Text(format!("n{i}")),
            ],
        })
        .collect()
}

async fn import(
    d: &DuckDbDriver,
    single: bool,
    on_error: RowErrorPolicy,
    batch: Vec<ImportedRow>,
) -> manta_core::Result<manta_core::driver::RowImportOutcome> {
    let (tx, rx) = mpsc::channel(4);
    let (ptx, mut prx) = mpsc::channel(64);
    tx.send(ImportBatchMsg::Batch(batch)).await.unwrap();
    tx.send(ImportBatchMsg::Finish).await.unwrap();
    drop(tx);
    tokio::spawn(async move { while prx.recv().await.is_some() {} });
    let plan = RowImportPlan {
        create_table_sql: None,
        target_table: "customers".into(),
        columns: vec!["id".into(), "name".into()],
        single_transaction: single,
        on_error,
    };
    d.import_rows("main", plan, rx, ptx).await
}

async fn customer_count(d: &DuckDbDriver) -> Value {
    d.execute_read("main", "SELECT count(*) FROM customers", None)
        .await
        .unwrap()
        .rows[0][0]
        .clone()
}

#[tokio::test]
async fn imports_rows_with_each_error_policy() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;

    let ok = import(&d, true, RowErrorPolicy::Rollback, rows(10..20, -1))
        .await
        .unwrap();
    assert_eq!((ok.inserted, ok.fatal_error), (10, None));
    assert_eq!(customer_count(&d).await, Value::Int(12));

    let rb = import(&d, true, RowErrorPolicy::Rollback, rows(20..30, 25))
        .await
        .unwrap();
    assert!(rb.rolled_back);
    assert_eq!(rb.fatal_error.unwrap().row_number, 25);
    assert_eq!(customer_count(&d).await, Value::Int(12));

    let skip = import(&d, false, RowErrorPolicy::Skip, rows(30..40, 35))
        .await
        .unwrap();
    assert_eq!((skip.inserted, skip.failed_count), (9, 1));
    assert_eq!(customer_count(&d).await, Value::Int(21));

    let stop = import(&d, false, RowErrorPolicy::StopKeep, rows(40..50, 43))
        .await
        .unwrap();
    assert_eq!(stop.inserted, 3);
    assert_eq!(stop.fatal_error.unwrap().row_number, 43);
    assert_eq!(customer_count(&d).await, Value::Int(24));

    let refused = import(&d, true, RowErrorPolicy::Skip, rows(50..51, -1)).await;
    assert!(matches!(refused, Err(MantaError::QueryRejected(_))));
}

#[tokio::test]
async fn imports_sql_and_rolls_back_on_failure() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;
    let run = |sqls: Vec<&'static str>, single: bool| {
        let d = &d;
        async move {
            let (tx, rx) = mpsc::channel(8);
            let (ptx, mut prx) = mpsc::channel(8);
            for (i, sql) in sqls.into_iter().enumerate() {
                tx.send(SqlStreamMsg::Statement(SqlChunk {
                    index: i as u64 + 1,
                    line: i as u64 + 1,
                    sql: sql.into(),
                }))
                .await
                .unwrap();
            }
            tx.send(SqlStreamMsg::Finish).await.unwrap();
            tokio::spawn(async move { while prx.recv().await.is_some() {} });
            d.import_sql("main", single, false, rx, ptx).await.unwrap()
        }
    };
    let ok = run(
        vec![
            "CREATE TABLE t (x INTEGER)",
            "INSERT INTO t VALUES (1), (2)",
        ],
        true,
    )
    .await;
    assert_eq!((ok.executed, ok.fatal_error), (2, None));

    let bad = run(
        vec!["INSERT INTO t VALUES (3)", "INSERT INTO nope VALUES (1)"],
        true,
    )
    .await;
    assert!(bad.rolled_back);
    assert_eq!(bad.fatal_error.unwrap().index, 2);
    let n = d
        .execute_read("main", "SELECT count(*) FROM t", None)
        .await
        .unwrap();
    assert_eq!(n.rows[0][0], Value::Int(2));
}

#[tokio::test]
async fn dropping_a_running_query_interrupts_it() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;
    let slow = d.execute_read(
        "main",
        "SELECT count(*) FROM range(100000000000) t(a, b)",
        None,
    );
    let started = std::time::Instant::now();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(300), slow)
            .await
            .is_err()
    );
    // The next call waits for the interrupted one to release the connection.
    let n = d.execute_read("main", "SELECT 1", None).await.unwrap();
    assert_eq!(n.rows[0][0], Value::Int(1));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[tokio::test]
async fn each_schema_is_a_database_and_scopes_unqualified_names() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;
    d.execute_write(
        "main",
        "CREATE SCHEMA analytics; CREATE TABLE analytics.events(n INTEGER); \
         INSERT INTO analytics.events VALUES (7)",
    )
    .await
    .unwrap();
    assert_eq!(d.list_databases().await.unwrap(), ["main", "analytics"]);

    let res = d
        .execute_read("analytics", "SELECT n FROM events", None)
        .await
        .unwrap();
    assert_eq!(res.rows, [[Value::Int(7)]]);
    // Back on `main`, the same unqualified name no longer resolves.
    assert!(
        d.execute_read("main", "SELECT n FROM events", None)
            .await
            .is_err()
    );

    let schema = d.get_schema("analytics", None).await.unwrap();
    let names: Vec<_> = schema.objects.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, ["events"]);
}

#[tokio::test]
async fn import_creates_the_new_table_in_the_selected_schema() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;
    d.execute_write("main", "CREATE SCHEMA analytics")
        .await
        .unwrap();
    let (tx, rx) = mpsc::channel(4);
    let (ptx, mut prx) = mpsc::channel(64);
    tx.send(ImportBatchMsg::Batch(vec![ImportedRow {
        row_number: 1,
        values: vec![Value::Text("9007199254740993".into())],
    }]))
    .await
    .unwrap();
    tx.send(ImportBatchMsg::Finish).await.unwrap();
    tokio::spawn(async move { while prx.recv().await.is_some() {} });
    let plan = RowImportPlan {
        // The app builds this DDL unqualified for every engine but PostgreSQL.
        create_table_sql: Some(r#"CREATE TABLE "events" ("id" BIGINT)"#.into()),
        target_table: "events".into(),
        columns: vec!["id".into()],
        single_transaction: true,
        on_error: RowErrorPolicy::Rollback,
    };
    let out = d.import_rows("analytics", plan, rx, ptx).await.unwrap();
    assert_eq!(out.inserted, 1, "{out:?}");
    let res = d
        .execute_read("main", "SELECT id FROM analytics.events", None)
        .await
        .unwrap();
    assert_eq!(res.rows, [[Value::Int(9_007_199_254_740_993)]]);
}

const MACRO_NOTE: &str = "DuckDB does not report parameter defaults; check them before re-running";

async fn with_routines(dir: &TempDir) -> DuckDbDriver {
    let d = open(dir).await;
    d.execute_script(
        "main",
        &[
            "CREATE MACRO add_tax(x, r) AS x * (1 + r)".into(),
            "CREATE MACRO paid_orders() AS TABLE SELECT * FROM orders WHERE status = 'paid'".into(),
            "CREATE SEQUENCE seq_orders START 10".into(),
        ],
        true,
        None,
    )
    .await
    .expect("routines");
    d
}

fn routine(kind: RoutineKind, name: &str, signature: Option<&str>) -> RoutineInfo {
    RoutineInfo {
        kind,
        schema: Some("main".into()),
        name: name.into(),
        signature: signature.map(Into::into),
        table: None,
    }
}

#[tokio::test]
async fn duckdb_lists_macros_and_sequences() {
    let dir = tempfile::tempdir().unwrap();
    let d = with_routines(&dir).await;
    assert_eq!(
        d.list_routines("main").await.unwrap(),
        vec![
            routine(RoutineKind::Sequence, "seq_orders", None),
            routine(RoutineKind::Macro, "add_tax", Some("x, r")),
            routine(RoutineKind::Macro, "paid_orders", Some("")),
        ]
    );
}

#[tokio::test]
async fn duckdb_macro_definition_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let d = with_routines(&dir).await;
    let def = d
        .routine_definition(
            "main",
            &routine(RoutineKind::Macro, "add_tax", Some("x, r")),
        )
        .await
        .unwrap()
        .unwrap();
    let ddl = def.ddl.unwrap();
    assert!(
        ddl.contains("add_tax\"(x, r)") && ddl.contains("(1 + r)"),
        "{ddl}"
    );
    assert_eq!(
        def.properties,
        vec![
            ("type".to_string(), "macro".to_string()),
            ("note".to_string(), MACRO_NOTE.to_string())
        ]
    );
    d.execute_script("main", &["DROP MACRO add_tax".into(), ddl], true, None)
        .await
        .expect("recreate");
    let gone = routine(RoutineKind::Macro, "nope", Some(""));
    assert!(d.routine_definition("main", &gone).await.unwrap().is_none());
}

#[tokio::test]
async fn duckdb_sequence_definition() {
    let dir = tempfile::tempdir().unwrap();
    let d = with_routines(&dir).await;
    let def = d
        .routine_definition("main", &routine(RoutineKind::Sequence, "seq_orders", None))
        .await
        .unwrap()
        .unwrap();
    let ddl = def.ddl.unwrap();
    assert!(
        ddl.contains("CREATE SEQUENCE") && ddl.contains("seq_orders"),
        "{ddl}"
    );
    assert!(
        def.properties
            .contains(&("start".to_string(), "10".to_string()))
    );
}

#[tokio::test]
async fn duckdb_table_macro_definition_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let d = with_routines(&dir).await;
    let def = d
        .routine_definition(
            "main",
            &routine(RoutineKind::Macro, "paid_orders", Some("")),
        )
        .await
        .unwrap()
        .unwrap();
    let ddl = def.ddl.unwrap();
    assert!(ddl.contains("AS TABLE"), "{ddl}");
    assert_eq!(
        def.properties,
        vec![
            ("type".to_string(), "table macro".to_string()),
            ("note".to_string(), MACRO_NOTE.to_string())
        ]
    );
    d.execute_script(
        "main",
        &["DROP MACRO TABLE paid_orders".into(), ddl],
        true,
        None,
    )
    .await
    .expect("recreate");
    let r = d
        .execute_read("main", "SELECT count(*) FROM paid_orders()", None)
        .await
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(2));
}

#[tokio::test]
async fn duckdb_view_definition_returns_sql_and_none_for_missing() {
    let dir = TempDir::new().unwrap();
    let d = open(&dir).await;
    let ddl = d
        .view_definition("main", Some("main"), "paid")
        .await
        .unwrap()
        .expect("paid view definition");
    assert!(ddl.to_ascii_uppercase().contains("CREATE VIEW"), "{ddl}");
    assert!(ddl.contains("paid"), "{ddl}");
    assert_eq!(
        d.view_definition("main", Some("main"), "missing_view")
            .await
            .unwrap(),
        None
    );
}
