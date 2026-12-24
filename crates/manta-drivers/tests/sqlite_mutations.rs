//! SQLite atomic `apply_mutations` tests (Insert, Update, Delete in one transaction).

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, DriverAdapter, PageRequest, RowDelete, RowInsert, RowMutation, SQLITE_ROWID_COL,
    Value,
};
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
            limit_one: false,
        }),
        RowMutation::Update(CellEdit {
            primary_key: vec![("id".into(), Value::Int(1))],
            column: "name".into(),
            new_value: Value::Text("renamed".into()),
            extra_sets: vec![],
            limit_one: false,
            unset_columns: Vec::new(),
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
                limit_one: false,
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

#[tokio::test]
async fn keyless_table_rowid_updates_and_deletes_single_duplicate_row() {
    let d = driver().await;
    d.execute_write(
        "main",
        "CREATE TABLE notes (title TEXT, body TEXT);
         INSERT INTO notes VALUES ('dup', 'same'), ('dup', 'same');
         CREATE VIEW v_notes AS SELECT title, body FROM notes;",
    )
    .await
    .unwrap();

    // Fetch page with hidden _rowid_ enabled.
    let page = d
        .fetch_page(
            "main",
            PageRequest {
                object: "notes".into(),
                limit: 50,
                offset: 0,
                filter: None,
                sort: Vec::new(),
                include_row_id: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        page.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        vec!["title", "body"]
    );
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.row_ids.len(), 2);
    assert_ne!(page.row_ids[0], page.row_ids[1]);

    // Coalesced 2-column UPDATE on only the first duplicate row using _rowid_.
    let affected = d
        .apply_mutations(
            "main",
            "notes",
            &[RowMutation::Update(CellEdit {
                primary_key: vec![(SQLITE_ROWID_COL.into(), page.row_ids[0].clone())],
                column: "title".into(),
                new_value: Value::Text("edited".into()),
                extra_sets: vec![("body".into(), Value::Null)],
                limit_one: false,
                unset_columns: Vec::new(),
            })],
        )
        .await
        .unwrap();
    assert_eq!(affected, 1);

    let after_edit = d
        .execute_read("main", "SELECT title, body FROM notes ORDER BY _rowid_", None)
        .await
        .unwrap();
    assert_eq!(
        after_edit.rows,
        vec![
            vec![Value::Text("edited".into()), Value::Null],
            vec![Value::Text("dup".into()), Value::Text("same".into())],
        ]
    );

    // DELETE only the second duplicate row using _rowid_.
    let del_affected = d
        .apply_mutations(
            "main",
            "notes",
            &[RowMutation::Delete(RowDelete {
                primary_key: vec![(SQLITE_ROWID_COL.into(), page.row_ids[1].clone())],
                limit_one: false,
            })],
        )
        .await
        .unwrap();
    assert_eq!(del_affected, 1);

    let after_del = d
        .execute_read("main", "SELECT title, body FROM notes", None)
        .await
        .unwrap();
    assert_eq!(
        after_del.rows,
        vec![vec![Value::Text("edited".into()), Value::Null]]
    );

    // Views fall back cleanly when include_row_id is requested.
    let view_page = d
        .fetch_page(
            "main",
            PageRequest {
                object: "v_notes".into(),
                limit: 50,
                offset: 0,
                filter: None,
                sort: Vec::new(),
                include_row_id: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(view_page.rows.len(), 1);
    assert!(view_page.row_ids.is_empty());
}
