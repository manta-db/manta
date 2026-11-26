//! PostgreSQL / MySQL / MariaDB driver tests.
//!
//! Unit tests always run. Live tests are `#[ignore]` and read `MANTA_TEST_PG_URL`
//! (`postgres://user:pass@host:port/db`) and `MANTA_TEST_MYSQL_URL`
//! (`mysql://user:pass@host:port/db`).

use std::sync::Arc;

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{CellEdit, DriverAdapter, DriverRegistry, PageRequest, Value};
use manta_drivers::register_builtin_drivers;
use manta_drivers::sql_util::{build_edit_sql_in, build_page_sql_in};
use manta_drivers::ssh::SshTunnelManager;

fn ssh_manager() -> Arc<SshTunnelManager> {
    Arc::new(SshTunnelManager::new(
        vec![],
        std::env::temp_dir().join("manta-test-kh"),
    ))
}

fn page_req() -> PageRequest {
    PageRequest {
        object: "orders".into(),
        limit: 50,
        offset: 100,
        sort: Some(manta_core::driver::SortSpec {
            column: "id".into(),
            direction: manta_core::driver::SortDirection::Desc,
        }),
        filter: Some("total > 5".into()),
    }
}

fn edit() -> CellEdit {
    CellEdit {
        primary_key: vec![("id".into(), Value::Int(1)), ("org".into(), Value::Int(2))],
        column: "status".into(),
        new_value: Value::Text("shipped".into()),
    }
}

#[test]
fn postgres_sql_building() {
    let (page, count) = build_page_sql_in(EngineKind::Postgres, Some("public"), &page_req());
    assert_eq!(
        page,
        "SELECT * FROM \"public\".\"orders\" WHERE (total > 5) ORDER BY \"id\" DESC LIMIT 50 OFFSET 100"
    );
    assert_eq!(
        count,
        "SELECT COUNT(*) FROM \"public\".\"orders\" WHERE (total > 5)"
    );
    assert_eq!(
        build_edit_sql_in(EngineKind::Postgres, Some("public"), "orders", &edit()).unwrap(),
        "UPDATE \"public\".\"orders\" SET \"status\" = $1 WHERE \"id\" = $2 AND \"org\" = $3"
    );
}

#[test]
fn mysql_sql_building() {
    let (page, count) = build_page_sql_in(EngineKind::MySql, Some("shop"), &page_req());
    assert_eq!(
        page,
        "SELECT * FROM `shop`.`orders` WHERE (total > 5) ORDER BY `id` DESC LIMIT 50 OFFSET 100"
    );
    assert_eq!(
        count,
        "SELECT COUNT(*) FROM `shop`.`orders` WHERE (total > 5)"
    );
    assert_eq!(
        build_edit_sql_in(EngineKind::MariaDb, Some("shop"), "orders", &edit()).unwrap(),
        "UPDATE `shop`.`orders` SET `status` = ? WHERE `id` = ? AND `org` = ?"
    );
}

#[test]
fn edit_sql_refuses_empty_primary_key_for_every_engine() {
    let mut e = edit();
    e.primary_key.clear();
    for engine in [
        EngineKind::Postgres,
        EngineKind::MySql,
        EngineKind::MariaDb,
        EngineKind::Sqlite,
    ] {
        let err = build_edit_sql_in(engine, None, "orders", &e).unwrap_err();
        assert!(
            matches!(err, MantaError::QueryRejected(_)),
            "{engine:?}: {err:?}"
        );
    }
}

#[test]
fn registry_has_sqlite_postgres_mysql_mariadb() {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, ssh_manager());
    for engine in [
        EngineKind::Sqlite,
        EngineKind::Postgres,
        EngineKind::MySql,
        EngineKind::MariaDb,
    ] {
        assert!(reg.supports(engine), "{engine:?} not registered");
    }
}

// ---------------------------------------------------------------- live helpers

fn config_from_url(url: &str, engine: EngineKind) -> (ConnectionConfig, ResolvedSecrets) {
    let rest = url.split_once("://").expect("scheme").1;
    let (auth, hostdb) = rest.split_once('@').expect("user:pass@host");
    let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
    let (hostport, db) = hostdb.split_once('/').unwrap_or((hostdb, ""));
    let (host, port) = hostport.split_once(':').expect("host:port");
    let mut cfg = ConnectionConfig::new("live", engine, EnvTag::Local);
    cfg.host = Some(host.into());
    cfg.port = Some(port.parse().unwrap());
    cfg.username = Some(user.into());
    cfg.default_database = (!db.is_empty()).then(|| db.to_string());
    let secrets = ResolvedSecrets {
        password: Some(pass.into()),
        ..Default::default()
    };
    (cfg, secrets)
}

async fn live(env: &str, engine: EngineKind) -> Arc<dyn DriverAdapter> {
    let url = std::env::var(env).unwrap_or_else(|_| panic!("{env} not set"));
    let (cfg, secrets) = config_from_url(&url, engine);
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, ssh_manager());
    reg.connect(cfg, secrets).await.expect("connect")
}

async fn pg() -> Arc<dyn DriverAdapter> {
    live("MANTA_TEST_PG_URL", EngineKind::Postgres).await
}

async fn mysql() -> Arc<dyn DriverAdapter> {
    let engine = match std::env::var("MANTA_TEST_MYSQL_ENGINE").as_deref() {
        Ok("mariadb") => EngineKind::MariaDb,
        _ => EngineKind::MySql,
    };
    live("MANTA_TEST_MYSQL_URL", engine).await
}

fn uniq(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn cell(r: &manta_core::driver::QueryResult, row: usize, col: usize) -> &Value {
    &r.rows[row][col]
}

// ---------------------------------------------------------------- postgres live

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_roundtrip() {
    let d = pg().await;
    let t = uniq("rt");
    d.execute_write(
        "postgres",
        &format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, name text NOT NULL, note text, n numeric, j jsonb, b bytea); \
             CREATE INDEX {t}_name ON {t}(name); \
             CREATE TABLE {t}_child (cid int PRIMARY KEY, pid int REFERENCES {t}(id)); \
             INSERT INTO {t} VALUES (1,'a',NULL,1.50,'{{\"k\":1}}','\\x0102'),(2,'b','x',2,'[]','\\x'),(3,'c','y',3,'{{}}','\\x')"
        ),
    )
    .await
    .unwrap();
    let dbs = d.list_databases().await.unwrap();
    assert!(dbs.iter().any(|n| n == "postgres"), "{dbs:?}");

    let schema = d.get_schema("postgres", Some(&t)).await.unwrap();
    assert_eq!(schema.objects.len(), 1);
    let o = &schema.objects[0];
    assert_eq!(o.name, t);
    assert_eq!(o.schema.as_deref(), Some("public"));
    assert_eq!(o.kind, "table");
    let id = o.columns.iter().find(|c| c.name == "id").unwrap();
    assert!(id.is_primary_key && !id.nullable);
    assert_eq!(id.data_type, "integer");
    assert!(
        o.columns
            .iter()
            .find(|c| c.name == "note")
            .unwrap()
            .nullable
    );
    assert!(
        o.indexes
            .iter()
            .any(|i| i.is_primary && i.columns == ["id"])
    );
    assert!(
        o.indexes
            .iter()
            .any(|i| i.name == format!("{t}_name") && !i.is_unique)
    );
    let child = d
        .get_schema("postgres", Some(&format!("public.{t}_child")))
        .await
        .unwrap();
    let fk = &child.objects[0].foreign_keys[0];
    assert_eq!(fk.columns, ["pid"]);
    assert_eq!(fk.referenced_columns, ["id"]);
    assert!(fk.referenced_table.ends_with(&t), "{}", fk.referenced_table);
    assert!(
        d.get_schema("postgres", Some("no_such_table"))
            .await
            .is_err()
    );

    let r = d
        .execute_read(
            "postgres",
            &format!("SELECT id, name, note, n, j, b FROM {t} ORDER BY id"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.rows.len(), 3);
    assert_eq!(*cell(&r, 0, 0), Value::Int(1));
    assert_eq!(*cell(&r, 0, 1), Value::Text("a".into()));
    assert_eq!(*cell(&r, 0, 2), Value::Null);
    assert_eq!(*cell(&r, 0, 3), Value::Text("1.50".into()));
    assert_eq!(*cell(&r, 0, 4), Value::Json(serde_json::json!({"k": 1})));
    assert_eq!(*cell(&r, 0, 5), Value::Bytes(vec![1, 2]));
    let limited = d
        .execute_read(
            "postgres",
            &format!("SELECT id FROM {t} ORDER BY id;"),
            Some(2),
        )
        .await
        .unwrap();
    assert_eq!(limited.rows.len(), 2);
    assert!(limited.truncated);

    let page = d
        .fetch_page(
            "postgres",
            PageRequest {
                object: t.clone(),
                limit: 2,
                offset: 1,
                sort: Some(manta_core::driver::SortSpec {
                    column: "id".into(),
                    direction: manta_core::driver::SortDirection::Asc,
                }),
                filter: Some("id > 0".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(page.total_count, Some(3));
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.rows[0][0], Value::Int(2));

    let w = d
        .execute_write(
            "postgres",
            &format!("UPDATE {t} SET note = 'z' WHERE id < 3"),
        )
        .await
        .unwrap();
    assert_eq!(w.rows_affected, 2);

    let n = d
        .apply_edits(
            "postgres",
            &t,
            &[
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(1))],
                    column: "name".into(),
                    new_value: Value::Text("A".into()),
                },
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(2))],
                    column: "n".into(),
                    new_value: Value::Text("9.25".into()),
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(n, 2);
    // Second edit fails (NOT NULL): the first must roll back too.
    let bad = d
        .apply_edits(
            "postgres",
            &t,
            &[
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(3))],
                    column: "name".into(),
                    new_value: Value::Text("C".into()),
                },
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(3))],
                    column: "name".into(),
                    new_value: Value::Null,
                },
            ],
        )
        .await;
    assert!(bad.is_err());
    let r = d
        .execute_read(
            "postgres",
            &format!("SELECT name FROM {t} WHERE id = 3"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(*cell(&r, 0, 0), Value::Text("c".into()));
    let empty_pk = d
        .apply_edits(
            "postgres",
            &t,
            &[CellEdit {
                primary_key: vec![],
                column: "name".into(),
                new_value: Value::Text("x".into()),
            }],
        )
        .await;
    assert!(matches!(empty_pk, Err(MantaError::QueryRejected(_))));

    d.execute_write("postgres", &format!("DROP TABLE {t}_child; DROP TABLE {t}"))
        .await
        .unwrap();
    d.close().await.unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_read_layer_blocks_nextval_and_insert() {
    let d = pg().await;
    let s = uniq("seq");
    let t = uniq("rl");
    d.execute_write(
        "postgres",
        &format!("CREATE SEQUENCE {s}; CREATE TABLE {t} (id int)"),
    )
    .await
    .unwrap();
    assert!(
        d.execute_read("postgres", &format!("SELECT nextval('{s}')"), None)
            .await
            .is_err()
    );
    d.execute_write("postgres", &format!("INSERT INTO {t} VALUES (1)"))
        .await
        .unwrap();
    assert!(
        d.execute_read("postgres", &format!("INSERT INTO {t} VALUES (1)"), None)
            .await
            .is_err()
    );
    // A multi-statement string must not be able to COMMIT out of the read-only transaction.
    assert!(
        d.execute_read(
            "postgres",
            &format!("SELECT 1; COMMIT; INSERT INTO {t} VALUES (2)"),
            None
        )
        .await
        .is_err()
    );
    // Raw page filter cannot write either.
    let page = d
        .fetch_page(
            "postgres",
            PageRequest {
                object: t.clone(),
                limit: 10,
                offset: 0,
                sort: None,
                filter: Some(format!("nextval('{s}') > 0")),
            },
        )
        .await;
    assert!(page.is_err());
    let r = d
        .execute_read("postgres", &format!("SELECT count(*) FROM {t}"), None)
        .await
        .unwrap();
    assert_eq!(*cell(&r, 0, 0), Value::Int(1));
    // The sequence was not advanced.
    let r = d
        .execute_write("postgres", &format!("SELECT nextval('{s}')"))
        .await
        .unwrap();
    let _ = r;
    let r = d
        .execute_read(
            "postgres",
            &format!("SELECT last_value, is_called FROM {s}"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(*cell(&r, 0, 0), Value::Int(1));
    d.execute_write("postgres", &format!("DROP TABLE {t}; DROP SEQUENCE {s}"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_failed_batch_leaves_clean_connection() {
    let d = pg().await;
    let t = uniq("fb");
    d.execute_write(
        "postgres",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY)"),
    )
    .await
    .unwrap();
    // BEGIN opens a transaction; the duplicate key then fails the batch.
    let err = d
        .execute_write(
            "postgres",
            &format!("BEGIN; INSERT INTO {t} VALUES (1); INSERT INTO {t} VALUES (1)"),
        )
        .await;
    assert!(err.is_err());
    // Run many ops: whichever pooled connection they land on must be usable and see no rows.
    for _ in 0..6 {
        let r = d
            .execute_read("postgres", &format!("SELECT count(*) FROM {t}"), None)
            .await
            .unwrap();
        assert_eq!(*cell(&r, 0, 0), Value::Int(0));
    }
    d.execute_write("postgres", &format!("INSERT INTO {t} VALUES (1)"))
        .await
        .unwrap();
    d.execute_write("postgres", &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_batch_leaving_transaction_open_is_rejected_and_rolled_back() {
    let d = pg().await;
    let t = uniq("ot");
    d.execute_write("postgres", &format!("CREATE TABLE {t} (id int)"))
        .await
        .unwrap();
    for stmt in [
        format!("BEGIN; INSERT INTO {t} VALUES (1)"),
        "BEGIN READ ONLY; SELECT 1".to_string(),
    ] {
        let err = d.execute_write("postgres", &stmt).await.unwrap_err();
        assert!(matches!(err, MantaError::QueryRejected(_)), "{err:?}");
    }
    for _ in 0..6 {
        let r = d
            .execute_read("postgres", &format!("SELECT count(*) FROM {t}"), None)
            .await
            .unwrap();
        assert_eq!(*cell(&r, 0, 0), Value::Int(0));
    }
    // A complete BEGIN..COMMIT batch is fine.
    d.execute_write(
        "postgres",
        &format!("BEGIN; INSERT INTO {t} VALUES (1); COMMIT"),
    )
    .await
    .unwrap();
    d.execute_write("postgres", &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_cancel_targets_only_the_inflight_query() {
    let d = Arc::new(pg_driver().await);
    // Unknown id is a no-op.
    d.cancel_query("999999").await.unwrap();
    let d2 = d.clone();
    let task = tokio::spawn(async move {
        d2.execute_read("postgres", "SELECT pg_sleep(30)", None)
            .await
    });
    let id = loop {
        if let Some(id) = d.in_flight().into_iter().next() {
            break id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    d.cancel_query(&id).await.unwrap();
    let res = tokio::time::timeout(std::time::Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
    assert!(res.is_err());
    assert!(d.in_flight().is_empty());
    // The pool still works.
    d.execute_read("postgres", "SELECT 1", None).await.unwrap();
}

async fn pg_driver() -> manta_drivers::postgres::PostgresDriver {
    let url = std::env::var("MANTA_TEST_PG_URL").expect("MANTA_TEST_PG_URL not set");
    let (cfg, secrets) = config_from_url(&url, EngineKind::Postgres);
    manta_drivers::postgres::PostgresDriver::connect(&cfg, &secrets, ssh_manager())
        .await
        .unwrap()
}

async fn mysql_driver() -> manta_drivers::mysql::MySqlDriver {
    let url = std::env::var("MANTA_TEST_MYSQL_URL").expect("MANTA_TEST_MYSQL_URL not set");
    let (cfg, secrets) = config_from_url(&url, EngineKind::MySql);
    manta_drivers::mysql::MySqlDriver::connect(&cfg, &secrets, ssh_manager())
        .await
        .unwrap()
}

// ---------------------------------------------------------------- mysql live

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_roundtrip() {
    let d = mysql().await;
    let db = "test";
    let t = uniq("rt");
    for stmt in [
        format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, name varchar(20) NOT NULL, note text, n decimal(10,2), j json, b blob, KEY {t}_name (name))"
        ),
        format!(
            "CREATE TABLE {t}_child (cid int PRIMARY KEY, pid int, FOREIGN KEY (pid) REFERENCES {t}(id))"
        ),
        format!(
            "INSERT INTO {t} VALUES (1,'a',NULL,1.50,'{{\"k\":1}}',x'0102'),(2,'b','x',2,'[]',x''),(3,'c','y',3,'{{}}',x'')"
        ),
    ] {
        d.execute_write(db, &stmt).await.unwrap();
    }
    let dbs = d.list_databases().await.unwrap();
    assert!(dbs.iter().any(|n| n == "test"), "{dbs:?}");

    let schema = d.get_schema(db, Some(&t)).await.unwrap();
    assert_eq!(schema.objects.len(), 1);
    let o = &schema.objects[0];
    assert_eq!(o.name, t);
    assert_eq!(o.schema.as_deref(), Some("test"));
    assert_eq!(o.kind, "table");
    let id = o.columns.iter().find(|c| c.name == "id").unwrap();
    assert!(id.is_primary_key && !id.nullable);
    assert!(
        o.columns
            .iter()
            .find(|c| c.name == "note")
            .unwrap()
            .nullable
    );
    assert!(
        o.indexes
            .iter()
            .any(|i| i.is_primary && i.columns == ["id"])
    );
    assert!(
        o.indexes
            .iter()
            .any(|i| i.name == format!("{t}_name") && !i.is_unique)
    );
    let child = d.get_schema(db, Some(&format!("{t}_child"))).await.unwrap();
    let fk = &child.objects[0].foreign_keys[0];
    assert_eq!(fk.columns, ["pid"]);
    assert_eq!(fk.referenced_columns, ["id"]);
    assert_eq!(fk.referenced_table, t);
    assert!(d.get_schema(db, Some("no_such_table")).await.is_err());

    let r = d
        .execute_read(
            db,
            &format!("SELECT id, name, note, n, j, b FROM {t} ORDER BY id"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.rows.len(), 3);
    assert_eq!(*cell(&r, 0, 0), Value::Int(1));
    assert_eq!(*cell(&r, 0, 1), Value::Text("a".into()));
    assert_eq!(*cell(&r, 0, 2), Value::Null);
    assert_eq!(*cell(&r, 0, 3), Value::Text("1.50".into()));
    if std::env::var("MANTA_TEST_MYSQL_ENGINE").as_deref() == Ok("mariadb") {
        // MariaDB's JSON is an alias of LONGTEXT, so the server reports plain text.
        assert_eq!(*cell(&r, 0, 4), Value::Text("{\"k\":1}".into()));
    } else {
        assert_eq!(*cell(&r, 0, 4), Value::Json(serde_json::json!({"k": 1})));
    }
    assert_eq!(*cell(&r, 0, 5), Value::Bytes(vec![1, 2]));
    let limited = d
        .execute_read(db, &format!("SELECT id FROM {t} ORDER BY id;"), Some(2))
        .await
        .unwrap();
    assert_eq!(limited.rows.len(), 2);
    assert!(limited.truncated);

    let page = d
        .fetch_page(
            db,
            PageRequest {
                object: t.clone(),
                limit: 2,
                offset: 1,
                sort: Some(manta_core::driver::SortSpec {
                    column: "id".into(),
                    direction: manta_core::driver::SortDirection::Asc,
                }),
                filter: Some("id > 0".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(page.total_count, Some(3));
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.rows[0][0], Value::Int(2));

    let w = d
        .execute_write(db, &format!("UPDATE {t} SET note = 'z' WHERE id < 3"))
        .await
        .unwrap();
    assert_eq!(w.rows_affected, 2);
    // Multi-statement batches report the sum over statements.
    let w = d
        .execute_write(
            db,
            &format!(
                "UPDATE {t} SET note = 'q' WHERE id = 1; UPDATE {t} SET note = 'q' WHERE id < 3"
            ),
        )
        .await
        .unwrap();
    assert_eq!(w.rows_affected, 3);

    let n = d
        .apply_edits(
            db,
            &t,
            &[
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(1))],
                    column: "name".into(),
                    new_value: Value::Text("A".into()),
                },
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(2))],
                    column: "n".into(),
                    new_value: Value::Text("9.25".into()),
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(n, 2);
    let bad = d
        .apply_edits(
            db,
            &t,
            &[
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(3))],
                    column: "name".into(),
                    new_value: Value::Text("C".into()),
                },
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(3))],
                    column: "name".into(),
                    new_value: Value::Null,
                },
            ],
        )
        .await;
    assert!(bad.is_err());
    let r = d
        .execute_read(db, &format!("SELECT name FROM {t} WHERE id = 3"), None)
        .await
        .unwrap();
    assert_eq!(*cell(&r, 0, 0), Value::Text("c".into()));
    let empty_pk = d
        .apply_edits(
            db,
            &t,
            &[CellEdit {
                primary_key: vec![],
                column: "name".into(),
                new_value: Value::Text("x".into()),
            }],
        )
        .await;
    assert!(matches!(empty_pk, Err(MantaError::QueryRejected(_))));

    d.execute_write(db, &format!("DROP TABLE {t}_child"))
        .await
        .unwrap();
    d.execute_write(db, &format!("DROP TABLE {t}"))
        .await
        .unwrap();
    d.close().await.unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_read_layer_blocks_insert() {
    let d = mysql().await;
    let db = "test";
    let t = uniq("rl");
    d.execute_write(db, &format!("CREATE TABLE {t} (id int)"))
        .await
        .unwrap();
    assert!(
        d.execute_read(db, &format!("INSERT INTO {t} VALUES (1)"), None)
            .await
            .is_err()
    );
    assert!(
        d.execute_read(db, &format!("CREATE TABLE {t}_x (id int)"), None)
            .await
            .is_err()
    );
    // A multi-statement string must not be able to COMMIT out of the read-only transaction.
    assert!(
        d.execute_read(
            db,
            &format!("SELECT 1; COMMIT; INSERT INTO {t} VALUES (2)"),
            None
        )
        .await
        .is_err()
    );
    let page = d
        .fetch_page(
            db,
            PageRequest {
                object: t.clone(),
                limit: 10,
                offset: 0,
                sort: None,
                filter: Some("1=1) UNION ALL SELECT 1 FROM (SELECT 1".into()),
            },
        )
        .await;
    let _ = page; // may or may not parse; it must never write
    let r = d
        .execute_read(db, &format!("SELECT count(*) FROM {t}"), None)
        .await
        .unwrap();
    assert_eq!(*cell(&r, 0, 0), Value::Int(0));
    d.execute_write(db, &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_failed_batch_and_open_transaction_leave_clean_connections() {
    let d = mysql().await;
    let db = "test";
    let t = uniq("fb");
    d.execute_write(
        db,
        &format!("CREATE TABLE {t} (id int PRIMARY KEY) ENGINE=InnoDB"),
    )
    .await
    .unwrap();
    let err = d
        .execute_write(
            db,
            &format!("START TRANSACTION; INSERT INTO {t} VALUES (1); INSERT INTO {t} VALUES (1)"),
        )
        .await;
    assert!(err.is_err());
    let err = d
        .execute_write(
            db,
            &format!("START TRANSACTION; INSERT INTO {t} VALUES (5)"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MantaError::QueryRejected(_)), "{err:?}");
    for _ in 0..6 {
        let r = d
            .execute_read(db, &format!("SELECT count(*) FROM {t}"), None)
            .await
            .unwrap();
        assert_eq!(*cell(&r, 0, 0), Value::Int(0));
    }
    d.execute_write(
        db,
        &format!("START TRANSACTION; INSERT INTO {t} VALUES (1); COMMIT"),
    )
    .await
    .unwrap();
    d.execute_write(db, &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_cancel_targets_only_the_inflight_query() {
    let d = Arc::new(mysql_driver().await);
    d.cancel_query("999999").await.unwrap();
    let d2 = d.clone();
    let task = tokio::spawn(async move { d2.execute_read("test", "SELECT SLEEP(30)", None).await });
    let id = loop {
        if let Some(id) = d.in_flight().into_iter().next() {
            break id;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    d.cancel_query(&id).await.unwrap();
    let res = tokio::time::timeout(std::time::Duration::from_secs(10), task)
        .await
        .unwrap();
    // MySQL reports a killed SLEEP as a successful row (1), not necessarily an error.
    let _ = res.unwrap();
    assert!(d.in_flight().is_empty());
    d.execute_read("test", "SELECT 1", None).await.unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_limit_fetches_only_what_is_needed_and_pool_stays_usable() {
    let d = pg().await;
    for _ in 0..12 {
        let r = d
            .execute_read(
                "postgres",
                "SELECT g FROM generate_series(1, 5000000) g",
                Some(5),
            )
            .await
            .unwrap();
        assert_eq!(r.rows.len(), 5);
        assert!(r.truncated);
    }
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_limit_abandons_big_result_and_pool_stays_usable() {
    let d = mysql().await;
    let t = uniq("big");
    d.execute_write(
        "test",
        &format!(
            "CREATE TABLE {t} (i int); \
             INSERT INTO {t} WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000) SELECT i FROM n"
        ),
    )
    .await
    .unwrap();
    for _ in 0..12 {
        // 10^9 rows if fully read.
        let r = d
            .execute_read(
                "test",
                &format!("SELECT a.i FROM {t} a, {t} b, {t} c"),
                Some(5),
            )
            .await
            .unwrap();
        assert_eq!(r.rows.len(), 5);
        assert!(r.truncated);
    }
    let r = d.execute_read("test", "SELECT 1", None).await.unwrap();
    assert_eq!(*cell(&r, 0, 0), Value::Int(1));
    d.execute_write("test", &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}
