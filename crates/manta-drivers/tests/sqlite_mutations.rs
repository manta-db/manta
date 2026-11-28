//! SQLite atomic `apply_mutations` tests (Insert, Update, Delete in one transaction).

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{CellEdit, DriverAdapter, RowDelete, RowInsert, RowMutation, Value};
use manta_drivers::sqlite::SqliteDriver;

async fn driver() -> SqliteDriver {
    let mut cfg = ConnectionConfig::new("mem", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(":memory:".into());
    let d = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();
    d.execute_write(
        "main",
        "CREATE TABLE items (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL DEFAULT 'anon',
            tag TEXT UNIQUE
        );
        INSERT INTO items VALUES (1, 'first', 't1'), (2, 'second', 't2');",
    )
    .await
    .unwrap();
    d
}

#[tokio::test]
async fn insert_update_delete_in_one_transaction() {
    let d = driver().await;
    let mutations = vec![
        RowMutation::Delete(RowDelete {
            primary_key: vec![("id".into(), Value::Int(2))],
        }),
        RowMutation::Update(CellEdit {
            primary_key: vec![("id".into(), Value::Int(1))],
            column: "name".into(),
            new_value: Value::Text("renamed".into()),
        }),
        RowMutation::Insert(RowInsert {
            values: vec![
                ("name".into(), Value::Text("third".into())),
                ("tag".into(), Value::Text("t2".into())),
            ],
        }),
        RowMutation::Insert(RowInsert { values: vec![] }),
    ];
    let affected = d
        .apply_mutations("main", "items", &mutations)
        .await
        .unwrap();
    assert_eq!(affected, 4);

    let res = d
        .execute_read("main", "SELECT id, name, tag FROM items ORDER BY id", None)
        .await
        .unwrap();
    assert_eq!(res.rows.len(), 3);
    assert_eq!(
        res.rows[0],
        vec![
            Value::Int(1),
            Value::Text("renamed".into()),
            Value::Text("t1".into())
        ]
    );
    assert_eq!(
        res.rows[1],
        vec![
            Value::Int(2),
            Value::Text("third".into()),
            Value::Text("t2".into())
        ]
    );
    assert_eq!(
        res.rows[2],
        vec![Value::Int(3), Value::Text("anon".into()), Value::Null]
    );
}

#[tokio::test]
async fn failed_mutation_rolls_back_entire_batch() {
    let d = driver().await;
    let mutations = vec![
        RowMutation::Insert(RowInsert {
            values: vec![
                ("name".into(), Value::Text("good".into())),
                ("tag".into(), Value::Text("t3".into())),
            ],
        }),
        RowMutation::Insert(RowInsert {
            values: vec![
                ("name".into(), Value::Text("dup".into())),
                ("tag".into(), Value::Text("t1".into())),
            ],
        }),
    ];
    let err = d
        .apply_mutations("main", "items", &mutations)
        .await
        .unwrap_err();
    assert!(matches!(err, MantaError::Driver(_)), "{err:?}");

    let res = d
        .execute_read("main", "SELECT COUNT(*) FROM items", None)
        .await
        .unwrap();
    assert_eq!(res.rows[0][0], Value::Int(2));
}

#[tokio::test]
async fn delete_without_pk_is_rejected() {
    let d = driver().await;
    let err = d
        .apply_mutations(
            "main",
            "items",
            &[RowMutation::Delete(RowDelete {
                primary_key: vec![],
            })],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MantaError::QueryRejected(_)), "{err:?}");

    let res = d
        .execute_read("main", "SELECT COUNT(*) FROM items", None)
        .await
        .unwrap();
    assert_eq!(res.rows[0][0], Value::Int(2));
}
