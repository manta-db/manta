//! SQLite foreign-key metadata, result column origin, and referencing keys.

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{ColumnOrigin, DriverAdapter};
use manta_drivers::sqlite::SqliteDriver;

async fn driver() -> SqliteDriver {
    let mut cfg = ConnectionConfig::new("mem", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(":memory:".into());
    SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap()
}

#[tokio::test]
async fn implicit_parent_key_is_resolved() {
    let d = driver().await;
    d.execute_write(
        "main",
        "CREATE TABLE parent (id INTEGER PRIMARY KEY, name TEXT);
         CREATE TABLE child (id INTEGER PRIMARY KEY, pid INTEGER REFERENCES parent);
         CREATE TABLE comp_parent (a INTEGER, b TEXT, PRIMARY KEY (b, a));
         CREATE TABLE comp_child (id INTEGER PRIMARY KEY, x TEXT, y INTEGER,
             FOREIGN KEY (x, y) REFERENCES comp_parent);",
    )
    .await
    .unwrap();

    let s = d.get_schema("main", Some("child")).await.unwrap();
    let fk = &s.objects[0].foreign_keys[0];
    assert_eq!(fk.referenced_table, "parent");
    assert_eq!(fk.columns, vec!["pid"]);
    assert_eq!(fk.referenced_columns, vec!["id"]);

    let cs = d.get_schema("main", Some("comp_child")).await.unwrap();
    let cfk = &cs.objects[0].foreign_keys[0];
    assert_eq!(cfk.referenced_table, "comp_parent");
    assert_eq!(cfk.columns, vec!["x", "y"]);
    assert_eq!(cfk.referenced_columns, vec!["b", "a"]);
}

#[tokio::test]
async fn missing_parent_leaves_columns_empty() {
    let d = driver().await;
    d.execute_write(
        "main",
        "CREATE TABLE orphan (id INTEGER PRIMARY KEY, pid INTEGER REFERENCES ghost);",
    )
    .await
    .unwrap();

    let s = d.get_schema("main", Some("orphan")).await.unwrap();
    let fk = &s.objects[0].foreign_keys[0];
    assert_eq!(fk.referenced_table, "ghost");
    assert!(
        fk.referenced_columns.is_empty(),
        "{:?}",
        fk.referenced_columns
    );
}

#[tokio::test]
async fn result_columns_have_origin() {
    let d = driver().await;
    d.execute_write(
        "main",
        "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT);
         CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers(id));
         INSERT INTO customers VALUES (1, 'Ada');
         INSERT INTO orders VALUES (10, 1);",
    )
    .await
    .unwrap();

    let res = d
        .execute_read(
            "main",
            "SELECT o.id, o.customer_id AS cid, c.name, count(*) OVER () AS n \
             FROM orders o JOIN customers c ON c.id = o.customer_id",
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        res.columns[0].origin,
        Some(ColumnOrigin {
            database: Some("main".into()),
            table: "orders".into(),
            column: "id".into(),
        })
    );
    assert_eq!(
        res.columns[1].origin,
        Some(ColumnOrigin {
            database: Some("main".into()),
            table: "orders".into(),
            column: "customer_id".into(),
        })
    );
    assert_eq!(
        res.columns[2].origin,
        Some(ColumnOrigin {
            database: Some("main".into()),
            table: "customers".into(),
            column: "name".into(),
        })
    );
    assert_eq!(res.columns[3].origin, None);
}

#[tokio::test]
async fn referencing_keys_finds_children() {
    let d = driver().await;
    d.execute_write(
        "main",
        "CREATE TABLE parent (a INTEGER, b TEXT, PRIMARY KEY (a, b));
         CREATE TABLE c_explicit (id INTEGER PRIMARY KEY, pa INTEGER, pb TEXT,
             FOREIGN KEY (pa, pb) REFERENCES parent(a, b));
         CREATE TABLE c_implicit (id INTEGER PRIMARY KEY, x INTEGER, y TEXT,
             FOREIGN KEY (x, y) REFERENCES PARENT);
         CREATE TABLE unrelated (id INTEGER PRIMARY KEY);",
    )
    .await
    .unwrap();

    let keys = d.referencing_keys("main", "parent").await.unwrap();
    assert_eq!(keys.len(), 2, "{keys:?}");
    let k1 = keys
        .iter()
        .find(|k| k.table == "c_explicit")
        .expect("c_explicit");
    assert_eq!(k1.columns, vec!["pa", "pb"]);
    assert_eq!(k1.referenced_columns, vec!["a", "b"]);
    let k2 = keys
        .iter()
        .find(|k| k.table == "c_implicit")
        .expect("c_implicit");
    assert_eq!(k2.columns, vec!["x", "y"]);
    assert_eq!(k2.referenced_columns, vec!["a", "b"]);
}

#[tokio::test]
async fn get_schema_matches_sqlite_table_case_insensitively() {
    let d = driver().await;
    d.execute_write(
        "main",
        "CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (id INTEGER PRIMARY KEY, pid INTEGER REFERENCES PARENT(ID));",
    )
    .await
    .unwrap();
    let child = d.get_schema("main", Some("child")).await.unwrap();
    let fk = &child.objects[0].foreign_keys[0];
    let target = d
        .get_schema("main", Some(&fk.referenced_table))
        .await
        .unwrap();
    assert_eq!(target.objects.len(), 1);
    assert_eq!(target.objects[0].name, "parent");
}

#[tokio::test]
async fn fk_actions_are_introspected() {
    let d = driver().await;
    d.execute_write(
        "main",
        "CREATE TABLE users (id INTEGER PRIMARY KEY);
         CREATE TABLE items (
             id INTEGER PRIMARY KEY,
             u INTEGER,
             FOREIGN KEY (u) REFERENCES users(id) ON DELETE CASCADE ON UPDATE SET NULL
         );",
    )
    .await
    .unwrap();

    let s = d.get_schema("main", Some("items")).await.unwrap();
    let fk = &s.objects[0].foreign_keys[0];
    assert_eq!(fk.on_delete.as_deref(), Some("CASCADE"));
    assert_eq!(fk.on_update.as_deref(), Some("SET NULL"));
}
