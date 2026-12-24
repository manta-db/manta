//! PostgreSQL / MySQL / MariaDB driver tests.
//!
//! Unit tests always run. Live tests are `#[ignore]` and read `MANTA_TEST_PG_URL`
//! (`postgres://user:pass@host:port/db`) and `MANTA_TEST_MYSQL_URL`
//! (`mysql://user:pass@host:port/db`).

use std::sync::Arc;

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, DriverAdapter, DriverRegistry, ImportBatchMsg, ImportedRow, PageRequest, RowDelete,
    RowErrorPolicy, RowImportPlan, RowImportProgress, RowInsert, RowMutation, SqlChunk,
    SqlImportProgress, SqlStreamMsg, Value,
};
use manta_drivers::register_builtin_drivers;
use manta_drivers::sql_util::{
    build_delete_sql_in, build_edit_sql_in, build_insert_sql_in, build_page_sql_in,
    build_select_sql_in,
};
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
        sort: vec![manta_core::driver::SortSpec {
            column: "id".into(),
            direction: manta_core::driver::SortDirection::Desc,
        }],
        filter: Some("total > 5".into()),
        include_row_id: false,
        ..Default::default()
    }
}

fn edit() -> CellEdit {
    CellEdit {
        primary_key: vec![("id".into(), Value::Int(1)), ("org".into(), Value::Int(2))],
        column: "status".into(),
        new_value: Value::Text("shipped".into()),
        extra_sets: vec![],
        limit_one: false,
        unset_columns: Vec::new(),
    }
}

#[test]
fn select_sql_matches_page_sql_without_limit() {
    let req = page_req();
    assert_eq!(
        build_select_sql_in(
            EngineKind::Postgres,
            Some("public"),
            "orders",
            Some("total > 5"),
            &req.sort
        ),
        "SELECT * FROM \"public\".\"orders\" WHERE (total > 5) ORDER BY \"id\" DESC"
    );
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
fn insert_and_delete_sql_building() {
    let ins = RowInsert {
        values: vec![
            ("customer_id".into(), Value::Int(42)),
            ("status".into(), Value::Text("paid".into())),
        ],
    };
    let empty_ins = RowInsert { values: vec![] };
    let del = RowDelete {
        primary_key: vec![("id".into(), Value::Int(1)), ("org".into(), Value::Int(2))],
        limit_one: false,
    };

    assert_eq!(
        build_insert_sql_in(EngineKind::Postgres, Some("public"), "orders", &ins),
        "INSERT INTO \"public\".\"orders\" (\"customer_id\", \"status\") VALUES ($1, $2)"
    );
    assert_eq!(
        build_insert_sql_in(EngineKind::Postgres, Some("public"), "orders", &empty_ins),
        "INSERT INTO \"public\".\"orders\" DEFAULT VALUES"
    );
    assert_eq!(
        build_delete_sql_in(EngineKind::Postgres, Some("public"), "orders", &del).unwrap(),
        "DELETE FROM \"public\".\"orders\" WHERE \"id\" = $1 AND \"org\" = $2"
    );

    assert_eq!(
        build_insert_sql_in(EngineKind::MySql, Some("shop"), "orders", &ins),
        "INSERT INTO `shop`.`orders` (`customer_id`, `status`) VALUES (?, ?)"
    );
    assert_eq!(
        build_insert_sql_in(EngineKind::MariaDb, Some("shop"), "orders", &empty_ins),
        "INSERT INTO `shop`.`orders` () VALUES ()"
    );
    assert_eq!(
        build_delete_sql_in(EngineKind::MySql, Some("shop"), "orders", &del).unwrap(),
        "DELETE FROM `shop`.`orders` WHERE `id` = ? AND `org` = ?"
    );

    assert_eq!(
        build_insert_sql_in(EngineKind::Sqlite, None, "orders", &ins),
        "INSERT INTO \"orders\" (\"customer_id\", \"status\") VALUES (?, ?)"
    );
    assert_eq!(
        build_insert_sql_in(EngineKind::Sqlite, None, "orders", &empty_ins),
        "INSERT INTO \"orders\" DEFAULT VALUES"
    );
    assert_eq!(
        build_delete_sql_in(EngineKind::Sqlite, None, "orders", &del).unwrap(),
        "DELETE FROM \"orders\" WHERE \"id\" = ? AND \"org\" = ?"
    );
}

#[test]
fn delete_sql_refuses_empty_primary_key_for_every_engine() {
    let del = RowDelete {
        primary_key: vec![],
        limit_one: false,
    };
    for engine in [
        EngineKind::Postgres,
        EngineKind::MySql,
        EngineKind::MariaDb,
        EngineKind::Sqlite,
    ] {
        let err = build_delete_sql_in(engine, None, "orders", &del).unwrap_err();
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

#[test]
fn redshift_registry_supports_redshift_engine() {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, ssh_manager());
    assert!(reg.supports(EngineKind::Redshift));
}

#[test]
fn doris_and_starrocks_registry_supports_engines() {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, ssh_manager());
    assert!(reg.supports(EngineKind::Doris));
    assert!(reg.supports(EngineKind::StarRocks));
}

#[cfg(feature = "questdb")]
#[test]
fn questdb_registry_supports_questdb_engine() {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, ssh_manager());
    assert!(reg.supports(EngineKind::QuestDb));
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
async fn live_pg_routines() {
    use manta_core::driver::{RoutineInfo, RoutineKind};
    let d = pg().await;
    let s = uniq("manta_rt");
    d.execute_write(
        "postgres",
        &format!(
            "CREATE SCHEMA {s}; \
             CREATE TABLE {s}.orders (id serial); \
             CREATE FUNCTION {s}.slugify(text) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT lower($1) $$; \
             CREATE FUNCTION {s}.slugify(text, int) RETURNS text LANGUAGE sql AS $$ SELECT lower($1) || $2 $$; \
             CREATE PROCEDURE {s}.refresh() LANGUAGE sql AS $$ SELECT 1 $$; \
             CREATE FUNCTION {s}.audit_fn() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$; \
             CREATE TRIGGER \"Order Audit\" AFTER INSERT OR UPDATE ON {s}.orders \
               FOR EACH ROW EXECUTE FUNCTION {s}.audit_fn(); \
             CREATE TABLE {s}.m (id int) PARTITION BY RANGE (id); \
             CREATE TABLE {s}.m1 PARTITION OF {s}.m FOR VALUES FROM (0) TO (10); \
             CREATE TABLE {s}.m2 PARTITION OF {s}.m FOR VALUES FROM (10) TO (20); \
             CREATE TRIGGER aud AFTER INSERT ON {s}.m \
               FOR EACH ROW EXECUTE FUNCTION {s}.audit_fn(); \
             CREATE TABLE {s}.ident (id bigint GENERATED ALWAYS AS IDENTITY);"
        ),
    )
    .await
    .unwrap();
    let all = d.list_routines("postgres").await.unwrap();
    let mine: Vec<&RoutineInfo> = all
        .iter()
        .filter(|r| r.schema.as_deref() == Some(s.as_str()))
        .collect();
    let find = |kind, name: &str| -> Vec<&RoutineInfo> {
        mine.iter()
            .copied()
            .filter(|r| r.kind == kind && r.name == name)
            .collect()
    };
    let slug = find(RoutineKind::Function, "slugify");
    let sigs: Vec<_> = slug.iter().map(|r| r.signature.as_deref()).collect();
    assert_eq!(sigs, [Some("text"), Some("text, integer")], "{mine:?}");
    let refresh = find(RoutineKind::Procedure, "refresh");
    assert_eq!(refresh.len(), 1);
    let trg = find(RoutineKind::Trigger, "Order Audit");
    assert_eq!(trg.len(), 1);
    assert_eq!(
        trg[0].table.as_deref(),
        Some(format!("{s}.orders").as_str())
    );
    let aud = find(RoutineKind::Trigger, "aud");
    assert_eq!(aud.len(), 1, "partition copies listed: {aud:?}");
    assert_eq!(aud[0].table.as_deref(), Some(format!("{s}.m").as_str()));
    let seq = find(RoutineKind::Sequence, "orders_id_seq");
    assert_eq!(seq.len(), 1);
    let iseq = find(RoutineKind::Sequence, "ident_id_seq");
    assert_eq!(iseq.len(), 1);
    let idef = d
        .routine_definition("postgres", iseq[0])
        .await
        .unwrap()
        .unwrap();
    assert!(
        idef.properties
            .contains(&("owned by".into(), "ident.id".into())),
        "{:?}",
        idef.properties
    );

    let def = d
        .routine_definition("postgres", slug[1])
        .await
        .unwrap()
        .unwrap();
    assert!(def.ddl.unwrap().contains("slugify(text, integer)"));
    let def = d
        .routine_definition("postgres", slug[0])
        .await
        .unwrap()
        .unwrap();
    assert!(def.ddl.unwrap().contains("slugify(text)"));
    let def = d
        .routine_definition("postgres", trg[0])
        .await
        .unwrap()
        .unwrap();
    for (k, v) in [
        ("timing", "AFTER"),
        ("events", "INSERT OR UPDATE"),
        ("enabled", "enabled"),
    ] {
        assert!(
            def.properties.contains(&(k.into(), v.into())),
            "{:?}",
            def.properties
        );
    }
    let def = d
        .routine_definition("postgres", seq[0])
        .await
        .unwrap()
        .unwrap();
    assert!(
        def.properties
            .contains(&("owned by".into(), "orders.id".into())),
        "{:?}",
        def.properties
    );

    d.execute_write("postgres", &format!("DROP PROCEDURE {s}.refresh()"))
        .await
        .unwrap();
    assert!(
        d.routine_definition("postgres", refresh[0])
            .await
            .unwrap()
            .is_none()
    );

    if d.execute_write("postgres", "CREATE EXTENSION IF NOT EXISTS pgcrypto")
        .await
        .is_ok()
    {
        let all = d.list_routines("postgres").await.unwrap();
        assert!(
            !all.iter()
                .any(|r| r.name == "gen_random_uuid" || r.name == "digest"),
            "extension members leaked"
        );
    }
    d.execute_write("postgres", &format!("DROP SCHEMA {s} CASCADE"))
        .await
        .unwrap();
}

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
                sort: vec![manta_core::driver::SortSpec {
                    column: "id".into(),
                    direction: manta_core::driver::SortDirection::Asc,
                }],
                filter: Some("id > 0".into()),
                include_row_id: false,
                ..Default::default()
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
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
                },
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(2))],
                    column: "n".into(),
                    new_value: Value::Text("9.25".into()),
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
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
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
                },
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(3))],
                    column: "name".into(),
                    new_value: Value::Null,
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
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
                extra_sets: vec![],
                limit_one: false,
                unset_columns: Vec::new(),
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
                sort: Vec::new(),
                filter: Some(format!("nextval('{s}') > 0")),
                include_row_id: false,
                ..Default::default()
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

// ---------------------------------------------------------------- mysql live

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_routines() {
    use manta_core::driver::{RoutineInfo, RoutineKind};
    let d = mysql().await;
    let db = uniq("manta_rt");
    d.execute_write("", &format!("CREATE DATABASE {db}"))
        .await
        .unwrap();
    for stmt in [
        "CREATE TABLE orders (id int)",
        "CREATE PROCEDURE refresh_stats(IN p_days INT) SELECT p_days",
        "CREATE FUNCTION add_tax(x DECIMAL(10,2)) RETURNS DECIMAL(10,2) DETERMINISTIC RETURN x * 1.2",
        "CREATE TRIGGER orders_bi BEFORE INSERT ON orders FOR EACH ROW SET NEW.id = NEW.id + 1",
    ] {
        d.execute_write(&db, stmt).await.unwrap();
    }
    let has_event = d
        .execute_write(
            &db,
            "CREATE EVENT purge ON SCHEDULE EVERY 1 DAY DO DELETE FROM orders",
        )
        .await
        .is_ok();
    let has_once = d
        .execute_write(
            &db,
            "CREATE EVENT once_ev ON SCHEDULE AT CURRENT_TIMESTAMP + INTERVAL 1 DAY DO DELETE FROM orders",
        )
        .await
        .is_ok();
    let is_maria = d.engine() == EngineKind::MariaDb;
    if is_maria {
        d.execute_write(&db, "CREATE SEQUENCE s1").await.unwrap();
    }

    let all = d.list_routines(&db).await.unwrap();
    assert!(all.iter().all(|r| r.schema.as_deref() == Some(db.as_str())));
    let find = |kind, name: &str| -> &RoutineInfo {
        all.iter()
            .find(|r| r.kind == kind && r.name == name)
            .unwrap_or_else(|| panic!("{kind:?} {name} missing: {all:?}"))
    };
    let proc_ = find(RoutineKind::Procedure, "refresh_stats");
    let func = find(RoutineKind::Function, "add_tax");
    let trg = find(RoutineKind::Trigger, "orders_bi");
    assert_eq!(trg.table.as_deref(), Some("orders"));
    assert_eq!(proc_.signature, None);
    let kinds: Vec<_> = all.iter().map(|r| r.kind).collect();
    assert!(
        kinds.windows(2).all(|w| (w[0] as u8) <= (w[1] as u8)),
        "{kinds:?}"
    );

    let ddl = |def: manta_core::driver::RoutineDefinition| def.ddl.unwrap();
    let def = d.routine_definition(&db, proc_).await.unwrap().unwrap();
    assert!(ddl(def).contains("refresh_stats"));
    let def = d.routine_definition(&db, func).await.unwrap().unwrap();
    assert!(
        def.properties
            .contains(&("deterministic".into(), "YES".into())),
        "{:?}",
        def.properties
    );
    assert!(ddl(def).contains("add_tax"));
    let def = d.routine_definition(&db, trg).await.unwrap().unwrap();
    for (k, v) in [
        ("timing", "BEFORE"),
        ("events", "INSERT"),
        ("table", "orders"),
    ] {
        assert!(
            def.properties.contains(&(k.into(), v.into())),
            "{:?}",
            def.properties
        );
    }
    assert!(ddl(def).contains("orders_bi"));
    if has_event {
        let ev = find(RoutineKind::Event, "purge");
        let def = d.routine_definition(&db, ev).await.unwrap().unwrap();
        assert!(ddl(def).contains("purge"));
    }
    if has_once {
        let ev = find(RoutineKind::Event, "once_ev");
        let def = d.routine_definition(&db, ev).await.unwrap().unwrap();
        let schedule = def.properties.iter().find(|(k, _)| k == "schedule");
        assert!(
            schedule.is_some_and(|(_, v)| !v.is_empty()),
            "{:?}",
            def.properties
        );
    }
    if is_maria {
        let seq = find(RoutineKind::Sequence, "s1");
        let def = d.routine_definition(&db, seq).await.unwrap().unwrap();
        assert!(ddl(def).contains("CREATE SEQUENCE"));
    }

    d.execute_write(&db, "DROP PROCEDURE refresh_stats")
        .await
        .unwrap();
    assert!(d.routine_definition(&db, proc_).await.unwrap().is_none());
    d.execute_write("", &format!("DROP DATABASE {db}"))
        .await
        .unwrap();
}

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
                sort: vec![manta_core::driver::SortSpec {
                    column: "id".into(),
                    direction: manta_core::driver::SortDirection::Asc,
                }],
                filter: Some("id > 0".into()),
                include_row_id: false,
                ..Default::default()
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
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
                },
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(2))],
                    column: "n".into(),
                    new_value: Value::Text("9.25".into()),
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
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
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
                },
                CellEdit {
                    primary_key: vec![("id".into(), Value::Int(3))],
                    column: "name".into(),
                    new_value: Value::Null,
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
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
                extra_sets: vec![],
                limit_one: false,
                unset_columns: Vec::new(),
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
                sort: Vec::new(),
                filter: Some("1=1) UNION ALL SELECT 1 FROM (SELECT 1".into()),
                include_row_id: false,
                ..Default::default()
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

// ---------------------------------------------------------------- cancel by drop

use std::time::{Duration, Instant};

async fn eventually(mut check: impl AsyncFnMut() -> bool) -> bool {
    for _ in 0..50 {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_dropping_a_future_cancels_that_query_server_side() {
    let d = pg().await;
    let monitor = pg().await;
    let t = uniq("cd");
    d.execute_write(
        "postgres",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY)"),
    )
    .await
    .unwrap();
    let sleeper = |tag: &str| format!("SELECT pg_sleep(30), '{tag}'");
    let tag = uniq("tag");
    let r = tokio::time::timeout(
        Duration::from_millis(300),
        d.execute_read("postgres", &sleeper(&tag), None),
    )
    .await;
    assert!(r.is_err());
    let tag2 = uniq("tag");
    let r = tokio::time::timeout(
        Duration::from_millis(300),
        d.execute_write("postgres", &sleeper(&tag2)),
    )
    .await;
    assert!(r.is_err());
    for tag in [&tag, &tag2] {
        let sql = format!(
            "SELECT count(*) FROM pg_stat_activity WHERE query LIKE '%pg_sleep(30), ''{tag}''%' AND pid <> pg_backend_pid() AND state = 'active'"
        );
        let gone = eventually(async || {
            let r = monitor.execute_read("postgres", &sql, None).await.unwrap();
            r.rows[0][0] == Value::Int(0)
        })
        .await;
        assert!(gone, "server-side query {tag} still running");
    }
    // The pool still works and a following query is not cancelled.
    for _ in 0..10 {
        let r = d
            .execute_read("postgres", "SELECT pg_sleep(0.3), 1", None)
            .await
            .unwrap();
        assert_eq!(r.rows[0][1], Value::Int(1));
    }
    d.execute_write("postgres", &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_dropping_a_future_cancels_that_query_server_side() {
    let d = mysql().await;
    let monitor = mysql().await;
    let tag = uniq("tag");
    let tag2 = uniq("tag");
    let r = tokio::time::timeout(
        Duration::from_millis(500),
        d.execute_read("test", &format!("SELECT SLEEP(30), '{tag}'"), None),
    )
    .await;
    assert!(r.is_err());
    let r = tokio::time::timeout(
        Duration::from_millis(500),
        d.execute_write("test", &format!("SELECT SLEEP(30), '{tag2}'")),
    )
    .await;
    assert!(r.is_err());
    for tag in [&tag, &tag2] {
        let sql = format!(
            "SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE INFO LIKE '%SLEEP(30), ''{tag}''%' AND ID <> CONNECTION_ID()"
        );
        let gone = eventually(async || {
            let r = monitor.execute_read("test", &sql, None).await.unwrap();
            r.rows[0][0] == Value::Int(0)
        })
        .await;
        assert!(gone, "server-side query {tag} still running");
    }
    for _ in 0..10 {
        let r = d
            .execute_read("test", "SELECT SLEEP(0.3), 1", None)
            .await
            .unwrap();
        assert_eq!(r.rows[0][1], Value::Int(1));
    }
}

// ---------------------------------------------------------------- pg session hygiene / limit

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_read_does_not_leave_advisory_locks_on_pooled_connections() {
    let d = pg().await;
    let observer = pg().await;
    // Layer 2 may or may not refuse this; either way no lock may outlive the call.
    for _ in 0..10 {
        let _ = d
            .execute_read("postgres", "SELECT pg_advisory_lock(42)", None)
            .await;
    }
    let r = observer
        .execute_read(
            "postgres",
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory'",
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.rows[0][0], Value::Int(0));
    // PREPARE (session state) must not survive on a pooled connection either.
    let _ = d
        .execute_read("postgres", "PREPARE manta_leak AS SELECT 1", None)
        .await;
    for _ in 0..10 {
        let r = d
            .execute_read(
                "postgres",
                "SELECT count(*) FROM pg_prepared_statements WHERE name = 'manta_leak'",
                None,
            )
            .await
            .unwrap();
        assert_eq!(r.rows[0][0], Value::Int(0));
    }
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_limit_applies_with_leading_comment_or_parenthesis() {
    let d = pg().await;
    let body = "SELECT g FROM generate_series(1, 8000000) g";
    for sql in [
        body.to_string(),
        format!("-- note\n{body}"),
        format!("/* x */ {body}"),
        format!("({body})"),
        format!("  \n ({body}) ;"),
    ] {
        let start = Instant::now();
        let r = d.execute_read("postgres", &sql, Some(5)).await.unwrap();
        assert_eq!(r.rows.len(), 5, "{sql}");
        assert!(r.truncated, "{sql}");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{sql} took {:?}",
            start.elapsed()
        );
    }
}

// ---------------------------------------------------------------- mysql TLS options

#[cfg(feature = "mysql")]
mod mysql_tls {
    use super::*;
    use manta_drivers::mysql::build_ssl_opts;

    fn tls_cfg() -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("t", EngineKind::MySql, EnvTag::Local);
        cfg.tls.enabled = true;
        cfg
    }

    #[test]
    fn trusts_system_roots_plus_ca_file_and_no_bundled_roots() {
        let secrets = ResolvedSecrets::default();
        let base = build_ssl_opts(&tls_cfg(), &secrets, None).unwrap();
        assert!(
            base.disable_built_in_roots(),
            "bundled webpki roots must be off"
        );
        assert!(!base.accept_invalid_certs());
        assert!(base.tls_hostname_override().is_none());

        let dir = tempfile::tempdir().unwrap();
        let ca = rcgen::generate_simple_self_signed(vec!["db.test".to_string()]).unwrap();
        let path = dir.path().join("ca.pem");
        std::fs::write(&path, ca.cert.pem()).unwrap();
        let mut cfg = tls_cfg();
        cfg.tls.ca_cert_path = Some(path);
        let with_ca = build_ssl_opts(&cfg, &secrets, Some("db.example.com")).unwrap();
        assert_eq!(with_ca.root_certs().len(), base.root_certs().len() + 1);
        assert!(with_ca.disable_built_in_roots());
        assert_eq!(with_ca.tls_hostname_override(), Some("db.example.com"));
    }

    #[test]
    fn rejects_unusable_ca_and_inconsistent_client_identity() {
        let secrets = ResolvedSecrets::default();
        let dir = tempfile::tempdir().unwrap();
        let junk = dir.path().join("junk.pem");
        std::fs::write(&junk, "not a certificate").unwrap();
        let mut cfg = tls_cfg();
        cfg.tls.ca_cert_path = Some(junk);
        assert!(matches!(
            build_ssl_opts(&cfg, &secrets, None),
            Err(MantaError::Connection(_))
        ));
        cfg.tls.ca_cert_path = Some(dir.path().join("missing.pem"));
        assert!(matches!(
            build_ssl_opts(&cfg, &secrets, None),
            Err(MantaError::Connection(_))
        ));

        let mut cfg = tls_cfg();
        cfg.tls.client_cert_path = Some(dir.path().join("client.pem"));
        assert!(matches!(
            build_ssl_opts(&cfg, &secrets, None),
            Err(MantaError::Auth(_))
        ));
        let key_only = ResolvedSecrets {
            tls_client_key_pem: Some("key".into()),
            ..Default::default()
        };
        assert!(matches!(
            build_ssl_opts(&tls_cfg(), &key_only, None),
            Err(MantaError::Auth(_))
        ));
    }

    #[test]
    fn danger_accept_invalid_certs_is_mapped() {
        let mut cfg = tls_cfg();
        cfg.tls.danger_accept_invalid_certs = true;
        let o = build_ssl_opts(&cfg, &ResolvedSecrets::default(), None).unwrap();
        assert!(o.accept_invalid_certs() && o.skip_domain_validation());
    }
}

// ---------------------------------------------------------------- ordinary errors never cancel

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_failed_edits_do_not_fire_cancels() {
    let d = mysql_driver().await;
    let db = "test";
    let t = uniq("ne");
    d.execute_write(db, &format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
        .await
        .unwrap();
    d.execute_write(db, &format!("INSERT INTO {t} VALUES (1, 1), (2, 2)"))
        .await
        .unwrap();
    let edit = |id: i64, col: &str, v: Value| CellEdit {
        primary_key: vec![("id".into(), Value::Int(id))],
        column: col.into(),
        new_value: v,
        extra_sets: vec![],
        limit_one: false,
        unset_columns: Vec::new(),
    };
    // Duplicate key, unknown column, empty primary key: routine errors.
    assert!(
        d.apply_edits(db, &t, &[edit(1, "id", Value::Int(2))])
            .await
            .is_err()
    );
    assert!(
        d.apply_edits(db, &t, &[edit(1, "nope", Value::Int(2))])
            .await
            .is_err()
    );
    let no_pk = CellEdit {
        primary_key: vec![],
        column: "v".into(),
        new_value: Value::Int(9),
        extra_sets: vec![],
        limit_one: false,
        unset_columns: Vec::new(),
    };
    assert!(d.apply_edits(db, &t, &[no_pk]).await.is_err());
    // Failed reads and writes too.
    assert!(d.execute_read(db, "SELEKT 1", None).await.is_err());
    assert!(
        d.execute_write(db, "INSERT INTO nonexistent_table VALUES (1)")
            .await
            .is_err()
    );
    assert_eq!(d.cancels_fired(), 0);
    d.execute_write(db, &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_failed_edits_do_not_fire_cancels() {
    let d = pg_driver().await;
    let t = uniq("ne");
    d.execute_write(
        "postgres",
        &format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"),
    )
    .await
    .unwrap();
    d.execute_write(
        "postgres",
        &format!("INSERT INTO {t} VALUES (1, 1), (2, 2)"),
    )
    .await
    .unwrap();
    let edit = |col: &str, v: Value| CellEdit {
        primary_key: vec![("id".into(), Value::Int(1))],
        column: col.into(),
        new_value: v,
        extra_sets: vec![],
        limit_one: false,
        unset_columns: Vec::new(),
    };
    assert!(
        d.apply_edits("postgres", &t, &[edit("id", Value::Int(2))])
            .await
            .is_err()
    );
    assert!(
        d.apply_edits("postgres", &t, &[edit("nope", Value::Int(2))])
            .await
            .is_err()
    );
    assert!(d.execute_read("postgres", "SELEKT 1", None).await.is_err());
    assert!(
        d.execute_write("postgres", "INSERT INTO nonexistent_table VALUES (1)")
            .await
            .is_err()
    );
    assert_eq!(d.cancels_fired(), 0);
    d.execute_write("postgres", &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}

// ------------------------------------------------------------- postgres stream_read

use manta_core::driver::{ReadBatch, ReadSource, SortDirection, SortSpec};

async fn pg_stream_table(d: &dyn DriverAdapter, rows: i64) -> String {
    let t = uniq("stream");
    d.execute_write(
        "postgres",
        &format!(
            "CREATE TABLE {t} (id bigint PRIMARY KEY, name text);
             INSERT INTO {t} SELECT g, 'row' || g FROM generate_series(1, {rows}) g"
        ),
    )
    .await
    .unwrap();
    t
}

fn batch_ids(batch: &ReadBatch) -> Vec<i64> {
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
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_stream_read_batches_and_snapshot() {
    let d = pg().await;
    let t = pg_stream_table(d.as_ref(), 2500).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let source = ReadSource::Object {
        object: t.clone(),
        filter: None,
        sort: vec![SortSpec {
            column: "id".into(),
            direction: SortDirection::Asc,
        }],
    };
    let run = d.stream_read("postgres", source, 1000, tx);
    let recv = async {
        let mut got = Vec::new();
        while let Some(b) = rx.recv().await {
            if got.len() == 1 {
                d.execute_write(
                    "postgres",
                    &format!("INSERT INTO {t} VALUES (99999, 'late')"),
                )
                .await
                .unwrap();
            }
            got.push(b);
        }
        got
    };
    let (res, got) = tokio::join!(run, recv);
    assert_eq!(res.unwrap(), 2500);
    match &got[0] {
        ReadBatch::Columns(c) => {
            let names: Vec<_> = c.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, ["id", "name"]);
        }
        other => panic!("{other:?}"),
    }
    let sizes: Vec<_> = got[1..].iter().map(|b| batch_ids(b).len()).collect();
    assert_eq!(sizes, [1000, 1000, 500]);
    let all: Vec<i64> = got[1..].iter().flat_map(batch_ids).collect();
    assert_eq!(all, (1..=2500).collect::<Vec<_>>());
    d.execute_write("postgres", &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_stream_read_object_filter_sort() {
    let d = pg().await;
    let t = pg_stream_table(d.as_ref(), 2500).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let source = ReadSource::Object {
        object: t.clone(),
        filter: Some("id <= 3".into()),
        sort: vec![SortSpec {
            column: "id".into(),
            direction: SortDirection::Desc,
        }],
    };
    let n = d.stream_read("postgres", source, 1000, tx).await.unwrap();
    assert_eq!(n, 3);
    assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
    assert_eq!(batch_ids(&rx.recv().await.unwrap()), [3, 2, 1]);

    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let source = ReadSource::Object {
        object: t.clone(),
        filter: Some("id < 0".into()),
        sort: Vec::new(),
    };
    assert_eq!(
        d.stream_read("postgres", source, 1000, tx).await.unwrap(),
        0
    );
    assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
    assert!(rx.recv().await.is_none());
    d.execute_write("postgres", &format!("DROP TABLE {t}"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_stream_read_explain_falls_back() {
    let d = pg().await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let n = d
        .stream_read(
            "postgres",
            ReadSource::Query("EXPLAIN SELECT 1".into()),
            1000,
            tx,
        )
        .await
        .unwrap();
    assert!(n >= 1);
    assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
    assert!(matches!(rx.recv().await, Some(ReadBatch::Rows(_))));
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_stream_read_dropped_receiver_leaves_pool_clean() {
    let d = pg().await;
    let observer = pg().await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let run = d.stream_read(
        "postgres",
        ReadSource::Query(
            "SELECT pg_backend_pid()::bigint AS pid, g FROM generate_series(1, 100000) g".into(),
        ),
        100,
        tx,
    );
    let recv = async {
        assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
        let pid = match rx.recv().await {
            Some(ReadBatch::Rows(rows)) => match rows[0][0] {
                Value::Int(p) => p,
                ref v => panic!("{v:?}"),
            },
            other => panic!("{other:?}"),
        };
        drop(rx);
        pid
    };
    let (res, pid) = tokio::join!(run, recv);
    assert!(res.unwrap() < 100000);
    // The streamed backend is either gone or idle: never left inside the transaction.
    let r = observer
        .execute_read(
            "postgres",
            &format!("SELECT state FROM pg_stat_activity WHERE pid = {pid}"),
            None,
        )
        .await
        .unwrap();
    if let Some(row) = r.rows.first() {
        assert_eq!(row[0], Value::Text("idle".into()), "backend {pid}");
    }
    // Whichever pooled connection serves these has no leftover cursor.
    for _ in 0..5 {
        let r = d
            .execute_read(
                "postgres",
                "SELECT count(*) FROM pg_cursors WHERE name <> 'manta_cur'",
                None,
            )
            .await
            .unwrap();
        assert_eq!(r.rows[0][0], Value::Int(0));
    }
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

// -------------------------------------------------------------- mysql stream_read

/// Drops a test table even when an assertion panics (own thread + runtime: `Drop` is sync).
struct DropTable(String);

impl Drop for DropTable {
    fn drop(&mut self) {
        let t = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let d = mysql().await;
                    let _ = d
                        .execute_write("", &format!("DROP TABLE IF EXISTS {t}"))
                        .await;
                })
        })
        .join();
    }
}

async fn mysql_stream_table(d: &dyn DriverAdapter, rows: i64) -> (String, DropTable) {
    let t = uniq("stream");
    let guard = DropTable(t.clone());
    d.execute_write(
        "",
        &format!(
            "CREATE TABLE {t} (id BIGINT PRIMARY KEY, name VARCHAR(32));
             INSERT INTO {t} WITH RECURSIVE s(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM s WHERE g < {rows})
             SELECT g, CONCAT('row', g) FROM s"
        ),
    )
    .await
    .unwrap();
    (t, guard)
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_stream_read_batches_and_snapshot() {
    let d = mysql().await;
    // The recursive CTE depth limit defaults to 1000, so insert in chunks of 1000.
    let t = uniq("stream");
    let _guard = DropTable(t.clone());
    d.execute_write(
        "",
        &format!("CREATE TABLE {t} (id BIGINT PRIMARY KEY, name VARCHAR(32))"),
    )
    .await
    .unwrap();
    for start in [0, 1000, 2000] {
        d.execute_write(
            "",
            &format!(
                "INSERT INTO {t} WITH RECURSIVE s(g) AS (SELECT {} UNION ALL SELECT g + 1 FROM s WHERE g < {})
                 SELECT g, CONCAT('row', g) FROM s",
                start + 1,
                (start + 1000).min(2500)
            ),
        )
        .await
        .unwrap();
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let source = ReadSource::Object {
        object: t.clone(),
        filter: None,
        sort: vec![SortSpec {
            column: "id".into(),
            direction: SortDirection::Asc,
        }],
    };
    let run = d.stream_read("", source, 1000, tx);
    let recv = async {
        let mut got = Vec::new();
        while let Some(b) = rx.recv().await {
            if got.len() == 1 {
                d.execute_write("", &format!("INSERT INTO {t} VALUES (99999, 'late')"))
                    .await
                    .unwrap();
            }
            got.push(b);
        }
        got
    };
    let (res, got) = tokio::join!(run, recv);
    assert_eq!(res.unwrap(), 2500);
    match &got[0] {
        ReadBatch::Columns(c) => {
            let names: Vec<_> = c.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, ["id", "name"]);
        }
        other => panic!("{other:?}"),
    }
    let sizes: Vec<_> = got[1..].iter().map(|b| batch_ids(b).len()).collect();
    assert_eq!(sizes, [1000, 1000, 500]);
    let all: Vec<i64> = got[1..].iter().flat_map(batch_ids).collect();
    assert_eq!(all, (1..=2500).collect::<Vec<_>>());
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_stream_read_object_filter_sort() {
    let d = mysql().await;
    let (t, _guard) = mysql_stream_table(d.as_ref(), 900).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let source = ReadSource::Object {
        object: t.clone(),
        filter: Some("id <= 3".into()),
        sort: vec![SortSpec {
            column: "id".into(),
            direction: SortDirection::Desc,
        }],
    };
    let n = d.stream_read("", source, 1000, tx).await.unwrap();
    assert_eq!(n, 3);
    assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
    assert_eq!(batch_ids(&rx.recv().await.unwrap()), [3, 2, 1]);

    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let source = ReadSource::Object {
        object: t.clone(),
        filter: Some("id < 0".into()),
        sort: Vec::new(),
    };
    assert_eq!(d.stream_read("", source, 1000, tx).await.unwrap(), 0);
    assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
    assert!(rx.recv().await.is_none());
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_stream_read_show_tables() {
    let d = mysql().await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let r = d
        .stream_read("", ReadSource::Query("SHOW TABLES".into()), 1000, tx)
        .await;
    assert!(r.is_ok(), "{r:?}");
    assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_stream_read_dropped_receiver_leaves_pool_clean() {
    let d = mysql().await;
    let observer = mysql().await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let run = d.stream_read(
        "",
        ReadSource::Query(
            "SELECT CONNECTION_ID() AS cid, a.ordinal_position AS g \
             FROM information_schema.columns a, information_schema.columns b"
                .into(),
        ),
        100,
        tx,
    );
    let recv = async {
        assert!(matches!(rx.recv().await, Some(ReadBatch::Columns(_))));
        let id = match rx.recv().await {
            Some(ReadBatch::Rows(rows)) => match rows[0][0] {
                Value::Int(p) => p,
                ref v => panic!("{v:?}"),
            },
            other => panic!("{other:?}"),
        };
        drop(rx);
        id
    };
    // The cross join has ~10M rows: finishing within the timeout means the server-side query
    // was killed; a plain drain of the unread rows would take far longer.
    let run = tokio::time::timeout(std::time::Duration::from_secs(5), run);
    let (res, id) = tokio::join!(run, recv);
    let sent = res
        .expect("stream_read must stop promptly (KILL QUERY)")
        .unwrap();
    assert!(sent < 1_000_000);
    // The streamed connection is either gone or sleeping: never still running the query.
    let r = observer
        .execute_read(
            "",
            &format!("SELECT command FROM information_schema.processlist WHERE id = {id}"),
            None,
        )
        .await
        .unwrap();
    if let Some(row) = r.rows.first() {
        assert_eq!(row[0], Value::Text("Sleep".into()), "connection {id}");
    }
    // ...and not inside a transaction.
    let r = observer
        .execute_read(
            "",
            &format!("SELECT COUNT(*) FROM information_schema.innodb_trx WHERE trx_mysql_thread_id = {id}"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        r.rows[0][0],
        Value::Int(0),
        "connection {id} still in a transaction"
    );
    // Whichever pooled connection serves these is writable again. Note: the pool resets
    // connections on return (COM_RESET_CONNECTION), which also rolls back and clears session
    // READ ONLY, so this and the checks above are a backstop, not proof that
    // `leave_read_only` ran; only the timeout above deterministically guards the kill.
    let t = uniq("writable");
    let _guard = DropTable(t.clone());
    d.execute_write("", &format!("CREATE TABLE {t} (a INT)"))
        .await
        .unwrap();
    for _ in 0..10 {
        d.execute_write("", &format!("INSERT INTO {t} VALUES (1)"))
            .await
            .unwrap();
    }
}

struct PgCleanup {
    stmts: Vec<String>,
}

impl Drop for PgCleanup {
    fn drop(&mut self) {
        let stmts = std::mem::take(&mut self.stmts);
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let d = pg().await;
                    for sql in stmts {
                        let _ = d.execute_write("postgres", &sql).await;
                    }
                });
        })
        .join();
    }
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_fk_referenced_table_is_schema_qualified() {
    let d = pg().await;
    let schema = uniq("s");
    let child = uniq("ord");
    let _cleanup = PgCleanup {
        stmts: vec![
            format!("DROP TABLE IF EXISTS public.{child}"),
            format!("DROP SCHEMA IF EXISTS {schema} CASCADE"),
        ],
    };
    d.execute_write(
        "postgres",
        &format!(
            "CREATE SCHEMA {schema}; \
             CREATE TABLE {schema}.\"Customers\" (id int PRIMARY KEY); \
             CREATE TABLE public.{child} (id int PRIMARY KEY, customer_id int REFERENCES {schema}.\"Customers\"(id))"
        ),
    )
    .await
    .unwrap();
    let s = d
        .get_schema("postgres", Some(&format!("public.{child}")))
        .await
        .unwrap();
    let fk = &s.objects[0].foreign_keys[0];
    assert_eq!(fk.referenced_table, format!("{schema}.Customers"));
    assert_eq!(fk.referenced_columns, vec!["id"]);
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_result_columns_have_origin() {
    use manta_core::driver::ColumnOrigin;
    let d = pg().await;
    let parent = uniq("cust");
    let child = uniq("ord");
    let _cleanup = PgCleanup {
        stmts: vec![
            format!("DROP TABLE IF EXISTS public.{child}"),
            format!("DROP TABLE IF EXISTS public.{parent}"),
        ],
    };
    d.execute_write(
        "postgres",
        &format!(
            "CREATE TABLE public.{parent} (id int PRIMARY KEY, name text); \
             CREATE TABLE public.{child} (id int PRIMARY KEY, customer_id int REFERENCES public.{parent}(id)); \
             INSERT INTO public.{parent} VALUES (1, 'Ada'); \
             INSERT INTO public.{child} VALUES (10, 1)"
        ),
    )
    .await
    .unwrap();
    let res = d
        .execute_read(
            "postgres",
            &format!(
                "SELECT o.id, o.customer_id AS cid, c.name, count(*) OVER () AS n \
                 FROM public.{child} o JOIN public.{parent} c ON c.id = o.customer_id"
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        res.columns[0].origin,
        Some(ColumnOrigin {
            database: None,
            table: format!("public.{child}"),
            column: "id".into(),
        })
    );
    assert_eq!(
        res.columns[1].origin,
        Some(ColumnOrigin {
            database: None,
            table: format!("public.{child}"),
            column: "customer_id".into(),
        })
    );
    assert_eq!(
        res.columns[2].origin,
        Some(ColumnOrigin {
            database: None,
            table: format!("public.{parent}"),
            column: "name".into(),
        })
    );
    assert_eq!(res.columns[3].origin, None);
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_referencing_keys() {
    let d = pg().await;
    let parent = uniq("p");
    let c1 = uniq("c1");
    let c2 = uniq("c2");
    let other_schema = uniq("s");
    let _cleanup = PgCleanup {
        stmts: vec![
            format!("DROP SCHEMA IF EXISTS {other_schema} CASCADE"),
            format!("DROP TABLE IF EXISTS public.{c1}"),
            format!("DROP TABLE IF EXISTS public.{parent}"),
        ],
    };
    d.execute_write(
        "postgres",
        &format!(
            "CREATE TABLE public.{parent} (a int, b int, PRIMARY KEY (a, b)); \
             CREATE TABLE public.{c1} (id int PRIMARY KEY, pa int, pb int, \
                CONSTRAINT fk_c1 FOREIGN KEY (pa, pb) REFERENCES public.{parent}(a, b)); \
             CREATE SCHEMA {other_schema}; \
             CREATE TABLE {other_schema}.{c2} (id int PRIMARY KEY, pa int, pb int, \
                CONSTRAINT fk_c2 FOREIGN KEY (pa, pb) REFERENCES public.{parent}(a, b))"
        ),
    )
    .await
    .unwrap();
    let keys = d
        .referencing_keys("postgres", &format!("public.{parent}"))
        .await
        .unwrap();
    assert_eq!(keys.len(), 2, "{keys:?}");
    let k1 = keys
        .iter()
        .find(|k| k.table == format!("public.{c1}"))
        .expect("c1 referencing key");
    assert_eq!(k1.columns, vec!["pa", "pb"]);
    assert_eq!(k1.referenced_columns, vec!["a", "b"]);
    assert_eq!(k1.database, None);
    let k2 = keys
        .iter()
        .find(|k| k.table == format!("{other_schema}.{c2}"))
        .expect("c2 referencing key");
    assert_eq!(k2.columns, vec!["pa", "pb"]);
    assert_eq!(k2.referenced_columns, vec!["a", "b"]);
    assert_eq!(k2.database, None);
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_apply_mutations_and_rollback() {
    let d = pg().await;
    let t = uniq("mut");
    let t_ident = uniq("ident");
    let _cleanup = PgCleanup {
        stmts: vec![
            format!("DROP TABLE IF EXISTS public.{t_ident}"),
            format!("DROP TABLE IF EXISTS public.{t}"),
        ],
    };
    d.execute_write(
        "postgres",
        &format!(
            "CREATE TABLE public.{t} (\
                id serial PRIMARY KEY, \
                name text NOT NULL DEFAULT 'anon', \
                tag text UNIQUE\
             ); \
             CREATE TABLE public.{t_ident} (\
                id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
                name text NOT NULL\
             ); \
             INSERT INTO public.{t} (name, tag) VALUES ('keep', 'k1'), ('drop', 'd1')"
        ),
    )
    .await
    .unwrap();

    let ident_schema = d
        .get_schema("postgres", Some(&format!("public.{t_ident}")))
        .await
        .unwrap();
    let ident_cols = &ident_schema.objects[0].columns;
    assert!(ident_cols[0].is_auto_generated, "{ident_cols:?}");
    assert!(!ident_cols[1].is_auto_generated, "{ident_cols:?}");

    // Batch 1: Insert with explicit values + Insert DEFAULT VALUES + Update + Delete.
    let affected = d
        .apply_mutations(
            "postgres",
            &format!("public.{t}"),
            &[
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("name".into(), Value::Text("added".into())),
                        ("tag".into(), Value::Text("a1".into())),
                    ],
                }),
                RowMutation::Insert(RowInsert { values: vec![] }),
                RowMutation::Update(CellEdit {
                    primary_key: vec![("id".into(), Value::Int(1))],
                    column: "name".into(),
                    new_value: Value::Text("kept".into()),
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
                }),
                RowMutation::Delete(RowDelete {
                    primary_key: vec![("id".into(), Value::Int(2))],
                    limit_one: false,
                }),
            ],
        )
        .await
        .unwrap();
    assert_eq!(affected, 4);

    let r = d
        .execute_read(
            "postgres",
            &format!("SELECT id, name, tag FROM public.{t} ORDER BY id"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        r.rows,
        vec![
            vec![
                Value::Int(1),
                Value::Text("kept".into()),
                Value::Text("k1".into()),
            ],
            vec![
                Value::Int(3),
                Value::Text("added".into()),
                Value::Text("a1".into()),
            ],
            vec![Value::Int(4), Value::Text("anon".into()), Value::Null],
        ]
    );

    // Batch 2: valid Insert + duplicate tag Insert -> error, first Insert must roll back.
    let err = d
        .apply_mutations(
            "postgres",
            &format!("public.{t}"),
            &[
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("name".into(), Value::Text("ghost".into())),
                        ("tag".into(), Value::Text("g1".into())),
                    ],
                }),
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("name".into(), Value::Text("dup".into())),
                        ("tag".into(), Value::Text("a1".into())),
                    ],
                }),
            ],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MantaError::Driver(_)), "{err:?}");

    // Verify rollback and pool cleanliness across several reads.
    for _ in 0..4 {
        let r = d
            .execute_read(
                "postgres",
                &format!("SELECT name FROM public.{t} ORDER BY id"),
                None,
            )
            .await
            .unwrap();
        let names: Vec<&Value> = r.rows.iter().map(|row| &row[0]).collect();
        assert_eq!(
            names,
            vec![
                &Value::Text("kept".into()),
                &Value::Text("added".into()),
                &Value::Text("anon".into()),
            ]
        );
    }
}

struct MySqlCleanup {
    stmts: Vec<String>,
}

impl Drop for MySqlCleanup {
    fn drop(&mut self) {
        let stmts = std::mem::take(&mut self.stmts);
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let d = mysql().await;
                    for sql in stmts {
                        let _ = d.execute_write("", &sql).await;
                    }
                });
        })
        .join();
    }
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_fk_has_referenced_database() {
    let d = mysql().await;
    let db = match d
        .execute_read("", "SELECT DATABASE()", None)
        .await
        .unwrap()
        .rows[0][0]
    {
        Value::Text(ref s) => s.clone(),
        ref v => panic!("unexpected DATABASE(): {v:?}"),
    };
    let parent = uniq("cust");
    let child_same = uniq("ord");
    let other_db = uniq("d");
    let child_other = uniq("ext");
    let _cleanup = MySqlCleanup {
        stmts: vec![
            format!("DROP DATABASE IF EXISTS `{other_db}`"),
            format!("DROP TABLE IF EXISTS `{db}`.`{child_same}`"),
            format!("DROP TABLE IF EXISTS `{db}`.`{parent}`"),
        ],
    };
    d.execute_write(
        &db,
        &format!("CREATE TABLE `{parent}` (id INT PRIMARY KEY)"),
    )
    .await
    .unwrap();
    d.execute_write(
        &db,
        &format!(
            "CREATE TABLE `{child_same}` (id INT PRIMARY KEY, customer_id INT, \
             FOREIGN KEY (customer_id) REFERENCES `{parent}`(id))"
        ),
    )
    .await
    .unwrap();
    d.execute_write(&db, &format!("CREATE DATABASE `{other_db}`"))
        .await
        .unwrap();
    d.execute_write(
        &other_db,
        &format!(
            "CREATE TABLE `{child_other}` (id INT PRIMARY KEY, customer_id INT, \
             FOREIGN KEY (customer_id) REFERENCES `{db}`.`{parent}`(id))"
        ),
    )
    .await
    .unwrap();

    let s_same = d.get_schema(&db, Some(&child_same)).await.unwrap();
    let fk_same = &s_same.objects[0].foreign_keys[0];
    assert_eq!(fk_same.referenced_table, parent);
    assert_eq!(fk_same.referenced_database.as_deref(), Some(db.as_str()));

    let s_other = d.get_schema(&other_db, Some(&child_other)).await.unwrap();
    let fk_other = &s_other.objects[0].foreign_keys[0];
    assert_eq!(fk_other.referenced_table, parent);
    assert_eq!(fk_other.referenced_database.as_deref(), Some(db.as_str()));
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_result_columns_have_origin() {
    use manta_core::driver::ColumnOrigin;
    let d = mysql().await;
    let db = match d
        .execute_read("", "SELECT DATABASE()", None)
        .await
        .unwrap()
        .rows[0][0]
    {
        Value::Text(ref s) => s.clone(),
        ref v => panic!("unexpected DATABASE(): {v:?}"),
    };
    let parent = uniq("cust");
    let child = uniq("ord");
    let _cleanup = MySqlCleanup {
        stmts: vec![
            format!("DROP TABLE IF EXISTS `{db}`.`{child}`"),
            format!("DROP TABLE IF EXISTS `{db}`.`{parent}`"),
        ],
    };
    d.execute_write(
        &db,
        &format!("CREATE TABLE `{parent}` (id INT PRIMARY KEY, name VARCHAR(64))"),
    )
    .await
    .unwrap();
    d.execute_write(
        &db,
        &format!(
            "CREATE TABLE `{child}` (id INT PRIMARY KEY, customer_id INT, \
             FOREIGN KEY (customer_id) REFERENCES `{parent}`(id))"
        ),
    )
    .await
    .unwrap();
    d.execute_write(&db, &format!("INSERT INTO `{parent}` VALUES (1, 'Ada')"))
        .await
        .unwrap();
    d.execute_write(&db, &format!("INSERT INTO `{child}` VALUES (10, 1)"))
        .await
        .unwrap();

    let res = d
        .execute_read(
            &db,
            &format!(
                "SELECT o.id, o.customer_id AS cid, c.name, COUNT(*) OVER () AS n \
                 FROM `{child}` o JOIN `{parent}` c ON c.id = o.customer_id"
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        res.columns[0].origin,
        Some(ColumnOrigin {
            database: Some(db.clone()),
            table: child.clone(),
            column: "id".into(),
        })
    );
    assert_eq!(
        res.columns[1].origin,
        Some(ColumnOrigin {
            database: Some(db.clone()),
            table: child.clone(),
            column: "customer_id".into(),
        })
    );
    assert_eq!(
        res.columns[2].origin,
        Some(ColumnOrigin {
            database: Some(db.clone()),
            table: parent.clone(),
            column: "name".into(),
        })
    );
    assert_eq!(res.columns[3].origin, None);
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_referencing_keys() {
    let d = mysql().await;
    let db = match d
        .execute_read("", "SELECT DATABASE()", None)
        .await
        .unwrap()
        .rows[0][0]
    {
        Value::Text(ref s) => s.clone(),
        ref v => panic!("unexpected DATABASE(): {v:?}"),
    };
    let parent = uniq("p");
    let c1 = uniq("c1");
    let other_db = uniq("d");
    let c2 = uniq("c2");
    let _cleanup = MySqlCleanup {
        stmts: vec![
            format!("DROP DATABASE IF EXISTS `{other_db}`"),
            format!("DROP TABLE IF EXISTS `{db}`.`{c1}`"),
            format!("DROP TABLE IF EXISTS `{db}`.`{parent}`"),
        ],
    };
    d.execute_write(
        &db,
        &format!("CREATE TABLE `{parent}` (a INT, b INT, PRIMARY KEY (a, b))"),
    )
    .await
    .unwrap();
    d.execute_write(
        &db,
        &format!(
            "CREATE TABLE `{c1}` (id INT PRIMARY KEY, pa INT, pb INT, \
             CONSTRAINT fk_c1 FOREIGN KEY (pa, pb) REFERENCES `{parent}`(a, b))"
        ),
    )
    .await
    .unwrap();
    d.execute_write(&db, &format!("CREATE DATABASE `{other_db}`"))
        .await
        .unwrap();
    d.execute_write(
        &other_db,
        &format!(
            "CREATE TABLE `{c2}` (id INT PRIMARY KEY, pa INT, pb INT, \
             CONSTRAINT fk_c2 FOREIGN KEY (pa, pb) REFERENCES `{db}`.`{parent}`(a, b))"
        ),
    )
    .await
    .unwrap();

    let keys = d.referencing_keys(&db, &parent).await.unwrap();
    assert_eq!(keys.len(), 2, "{keys:?}");
    let k1 = keys
        .iter()
        .find(|k| k.table == c1 && k.database.as_deref() == Some(db.as_str()))
        .expect("same-db referencing key");
    assert_eq!(k1.columns, vec!["pa", "pb"]);
    assert_eq!(k1.referenced_columns, vec!["a", "b"]);
    let k2 = keys
        .iter()
        .find(|k| k.table == c2 && k.database.as_deref() == Some(other_db.as_str()))
        .expect("cross-db referencing key");
    assert_eq!(k2.columns, vec!["pa", "pb"]);
    assert_eq!(k2.referenced_columns, vec!["a", "b"]);
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_apply_mutations_and_rollback() {
    let d = mysql().await;
    let db = "test";
    let t = uniq("mut");
    let _cleanup = MySqlCleanup {
        stmts: vec![format!("DROP TABLE IF EXISTS `{db}`.`{t}`")],
    };
    d.execute_write(
        db,
        &format!(
            "CREATE TABLE `{t}` (\
                id INT AUTO_INCREMENT PRIMARY KEY, \
                name VARCHAR(64) NOT NULL DEFAULT 'anon', \
                tag VARCHAR(64) UNIQUE\
             ) ENGINE=InnoDB"
        ),
    )
    .await
    .unwrap();
    d.execute_write(
        db,
        &format!("INSERT INTO `{t}` (name, tag) VALUES ('keep', 'k1'), ('drop', 'd1')"),
    )
    .await
    .unwrap();

    let my_schema = d.get_schema(db, Some(&t)).await.unwrap();
    let my_cols = &my_schema.objects[0].columns;
    assert!(my_cols[0].is_auto_generated, "{my_cols:?}");
    assert!(!my_cols[1].is_auto_generated, "{my_cols:?}");

    // Batch 1: explicit Insert + empty Insert (() VALUES ()) + Update + Delete.
    let affected = d
        .apply_mutations(
            db,
            &t,
            &[
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("name".into(), Value::Text("added".into())),
                        ("tag".into(), Value::Text("a1".into())),
                    ],
                }),
                RowMutation::Insert(RowInsert { values: vec![] }),
                RowMutation::Update(CellEdit {
                    primary_key: vec![("id".into(), Value::Int(1))],
                    column: "name".into(),
                    new_value: Value::Text("kept".into()),
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
                }),
                RowMutation::Delete(RowDelete {
                    primary_key: vec![("id".into(), Value::Int(2))],
                    limit_one: false,
                }),
            ],
        )
        .await
        .unwrap();
    assert_eq!(affected, 4);

    let r = d
        .execute_read(
            db,
            &format!("SELECT id, name, tag FROM `{t}` ORDER BY id"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        r.rows,
        vec![
            vec![
                Value::Int(1),
                Value::Text("kept".into()),
                Value::Text("k1".into()),
            ],
            vec![
                Value::Int(3),
                Value::Text("added".into()),
                Value::Text("a1".into()),
            ],
            vec![Value::Int(4), Value::Text("anon".into()), Value::Null],
        ]
    );

    // Batch 2: valid Insert + duplicate tag Insert -> error, first Insert rolled back.
    let err = d
        .apply_mutations(
            db,
            &t,
            &[
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("name".into(), Value::Text("ghost".into())),
                        ("tag".into(), Value::Text("g1".into())),
                    ],
                }),
                RowMutation::Insert(RowInsert {
                    values: vec![
                        ("name".into(), Value::Text("dup".into())),
                        ("tag".into(), Value::Text("a1".into())),
                    ],
                }),
            ],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MantaError::Driver(_)), "{err:?}");

    let r = d
        .execute_read(db, &format!("SELECT name FROM `{t}` ORDER BY id"), None)
        .await
        .unwrap();
    let names: Vec<&Value> = r.rows.iter().map(|row| &row[0]).collect();
    assert_eq!(
        names,
        vec![
            &Value::Text("kept".into()),
            &Value::Text("added".into()),
            &Value::Text("anon".into()),
        ]
    );
}

#[tokio::test]
#[ignore = "requires MANTA_TEST_PG_URL"]
async fn pg_import_rows_rollback_and_skip_with_savepoint() {
    let d = pg().await;
    let t = uniq("manta_imp_pg");
    d.execute_write(
        "postgres",
        &format!(
            "CREATE TABLE public.\"{t}\" (id INT PRIMARY KEY, amount NUMERIC(10,2) NOT NULL, meta JSONB)"
        ),
    )
    .await
    .unwrap();

    // 1. Rollback on duplicate PK reports exact row_number and leaves 0 rows.
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let (ptx, mut prx) = tokio::sync::mpsc::channel::<RowImportProgress>(8);
    let plan = RowImportPlan {
        create_table_sql: None,
        target_table: format!("public.{t}"),
        columns: vec!["id".into(), "amount".into(), "meta".into()],
        single_transaction: true,
        on_error: RowErrorPolicy::Rollback,
    };
    tokio::spawn(async move {
        tx.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![
                    Value::Int(1),
                    Value::Text("12.50".into()),
                    Value::Json(serde_json::json!({"ok": true})),
                ],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(1), Value::Text("9.99".into()), Value::Null],
            },
        ]))
        .await
        .unwrap();
        let _ = tx.send(ImportBatchMsg::Finish).await;
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });
    let out = d.import_rows("postgres", plan, rx, ptx).await.unwrap();
    assert!(out.rolled_back);
    assert_eq!(out.fatal_error.unwrap().row_number, 2);

    // 2. Skip recovers via SAVEPOINT inside one transaction.
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let (ptx, mut prx) = tokio::sync::mpsc::channel::<RowImportProgress>(8);
    let plan_skip = RowImportPlan {
        create_table_sql: None,
        target_table: format!("public.{t}"),
        columns: vec!["id".into(), "amount".into(), "meta".into()],
        single_transaction: true,
        on_error: RowErrorPolicy::Skip,
    };
    tokio::spawn(async move {
        tx.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Int(1), Value::Text("12.50".into()), Value::Null],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(1), Value::Text("0.00".into()), Value::Null],
            },
            ImportedRow {
                row_number: 3,
                values: vec![Value::Int(2), Value::Text("25.00".into()), Value::Null],
            },
        ]))
        .await
        .unwrap();
        tx.send(ImportBatchMsg::Finish).await.unwrap();
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });
    let out = d.import_rows("postgres", plan_skip, rx, ptx).await.unwrap();
    assert_eq!(out.inserted, 2);
    assert_eq!(out.failed_count, 1);

    let _ = d
        .execute_write("postgres", &format!("DROP TABLE IF EXISTS public.\"{t}\""))
        .await;
}

#[tokio::test]
#[ignore = "requires MANTA_TEST_PG_URL"]
async fn pg_import_sql_session_isolation_discards_connection() {
    let d = pg().await;
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let (ptx, mut prx) = tokio::sync::mpsc::channel::<SqlImportProgress>(8);
    tokio::spawn(async move {
        tx.send(SqlStreamMsg::Statement(SqlChunk {
            index: 1,
            line: 1,
            sql: "SET work_mem = '1234kB'".into(),
        }))
        .await
        .unwrap();
        tx.send(SqlStreamMsg::Finish).await.unwrap();
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });
    let out = d.import_sql("postgres", false, false, rx, ptx).await.unwrap();
    assert_eq!(out.executed, 1);
    let check = d.execute_read("postgres", "SHOW work_mem", None).await.unwrap();
    assert_ne!(cell(&check, 0, 0), &Value::Text("1234kB".into()));
}

#[tokio::test]
#[ignore = "requires MANTA_TEST_MYSQL_URL"]
async fn mysql_import_rows_new_table_rollback_drops_created_table() {
    let d = mysql().await;
    let db = "test";
    let t = uniq("manta_imp_my");
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let (ptx, mut prx) = tokio::sync::mpsc::channel::<RowImportProgress>(8);
    let plan = RowImportPlan {
        create_table_sql: Some(format!(
            "CREATE TABLE `{t}` (`id` INT PRIMARY KEY, `v` VARCHAR(32) NOT NULL)"
        )),
        target_table: t.clone(),
        columns: vec!["id".into(), "v".into()],
        single_transaction: true,
        on_error: RowErrorPolicy::Rollback,
    };
    tokio::spawn(async move {
        tx.send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Int(1), Value::Text("a".into())],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Int(1), Value::Text("dup".into())],
            },
        ]))
        .await
        .unwrap();
        let _ = tx.send(ImportBatchMsg::Finish).await;
    });
    tokio::spawn(async move { while prx.recv().await.is_some() {} });
    let out = d.import_rows(db, plan, rx, ptx).await.unwrap();
    assert!(out.rolled_back);
    let schema = d.get_schema(db, None).await.unwrap();
    assert!(!schema.objects.iter().any(|o| o.name == t));
}

#[tokio::test]
#[ignore = "requires MANTA_TEST_PG_URL"]
async fn pg_execute_script_atomicity_and_open_tx_guard() {
    let d = pg().await;
    let t = uniq("manta_scr_pg");
    d.execute_write(
        "postgres",
        &format!("CREATE TABLE public.\"{t}\" (id INT PRIMARY KEY, name TEXT)"),
    )
    .await
    .unwrap();

    // Mixed write + SELECT succeeds and returns trailing rows.
    let res = d
        .execute_script(
            "postgres",
            &[
                format!("INSERT INTO public.\"{t}\" VALUES (1, 'a')"),
                format!("INSERT INTO public.\"{t}\" VALUES (2, 'b')"),
                format!("SELECT id, name FROM public.\"{t}\" ORDER BY id"),
            ],
            true,
            Some(10),
        )
        .await
        .unwrap();
    assert_eq!(res.statements_executed, 3);
    assert_eq!(res.total_rows_affected, 2);
    assert_eq!(res.last_result.unwrap().rows.len(), 2);

    // Failure on statement #2 rolls back statement #1.
    let err = d
        .execute_script(
            "postgres",
            &[
                format!("INSERT INTO public.\"{t}\" VALUES (3, 'c')"),
                format!("INSERT INTO public.\"{t}\" VALUES (1, 'dup')"),
            ],
            true,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("#2"), "{err}");
    let count = d
        .execute_read("postgres", &format!("SELECT count(*) FROM public.\"{t}\""), None)
        .await
        .unwrap();
    assert_eq!(cell(&count, 0, 0), &Value::Int(2));

    // Unclosed explicit BEGIN under !wrap_tx is rejected and rolled back.
    let err = d
        .execute_script(
            "postgres",
            &[
                "BEGIN".into(),
                format!("INSERT INTO public.\"{t}\" VALUES (9, 'open')"),
            ],
            false,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MantaError::QueryRejected(_)), "{err:?}");

    let _ = d
        .execute_write("postgres", &format!("DROP TABLE IF EXISTS public.\"{t}\""))
        .await;
}

#[tokio::test]
#[ignore = "requires MANTA_TEST_MYSQL_URL"]
async fn mysql_execute_script_atomicity_and_open_tx_guard() {
    let d = mysql().await;
    let db = "test";
    let t = uniq("manta_scr_my");
    d.execute_write(
        db,
        &format!("CREATE TABLE `{t}` (`id` INT PRIMARY KEY, `name` VARCHAR(32))"),
    )
    .await
    .unwrap();

    let res = d
        .execute_script(
            db,
            &[
                format!("INSERT INTO `{t}` VALUES (1, 'a')"),
                format!("INSERT INTO `{t}` VALUES (2, 'b')"),
                format!("SELECT id, name FROM `{t}` ORDER BY id"),
            ],
            true,
            Some(10),
        )
        .await
        .unwrap();
    assert_eq!(res.statements_executed, 3);
    assert_eq!(res.total_rows_affected, 2);
    assert_eq!(res.last_result.unwrap().rows.len(), 2);

    let err = d
        .execute_script(
            db,
            &[
                format!("INSERT INTO `{t}` VALUES (3, 'c')"),
                format!("INSERT INTO `{t}` VALUES (1, 'dup')"),
            ],
            true,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("#2"), "{err}");

    let err = d
        .execute_script(
            db,
            &[
                "START TRANSACTION".into(),
                format!("INSERT INTO `{t}` VALUES (9, 'open')"),
            ],
            false,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MantaError::QueryRejected(_)), "{err:?}");

    let _ = d
        .execute_write(db, &format!("DROP TABLE IF EXISTS `{t}`"))
        .await;
}

/// Whole-database introspection gathers every table's metadata in shared queries; each
/// column, index and foreign key must still land on the table that owns it.
#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_whole_database_schema_attributes_metadata_to_owning_table() {
    let d = pg().await;
    let (a, b) = (uniq("ga"), uniq("gb"));
    d.execute_write(
        "postgres",
        &format!(
            "CREATE TABLE {a} (id int PRIMARY KEY, x text UNIQUE); \
             CREATE TABLE {b} (k int, j int, a_id int REFERENCES {a}(id), PRIMARY KEY (j, k)); \
             CREATE INDEX {b}_aid ON {b}(a_id);"
        ),
    )
    .await
    .unwrap();
    let all = d.get_schema("postgres", None).await.unwrap();
    let get = |n: &str| all.objects.iter().find(|o| o.name == n).unwrap();
    let names = |cols: &[manta_core::driver::ColumnInfo]| {
        cols.iter().map(|c| c.name.clone()).collect::<Vec<_>>()
    };
    let (oa, ob) = (get(&a), get(&b));
    assert_eq!(names(&oa.columns), ["id", "x"]);
    assert_eq!(names(&ob.columns), ["k", "j", "a_id"]);
    let pks = |o: &manta_core::driver::ObjectSchema| {
        o.columns
            .iter()
            .filter(|c| c.is_primary_key)
            .map(|c| c.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(pks(oa), ["id"]);
    assert_eq!(pks(ob), ["k", "j"]);
    assert_eq!(oa.indexes.len(), 2, "{:?}", oa.indexes);
    assert!(oa.foreign_keys.is_empty());
    assert_eq!(ob.indexes.len(), 2, "{:?}", ob.indexes);
    assert!(
        ob.indexes
            .iter()
            .any(|i| i.is_primary && i.columns == ["j", "k"])
    );
    assert_eq!(ob.foreign_keys.len(), 1);
    assert_eq!(ob.foreign_keys[0].columns, ["a_id"]);
    assert_eq!(ob.foreign_keys[0].referenced_table, format!("public.{a}"));
    // The single-object path returns the same thing as the whole-database path.
    assert_eq!(
        &d.get_schema("postgres", Some(&b)).await.unwrap().objects[0],
        ob
    );
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_whole_database_schema_attributes_metadata_to_owning_table() {
    let d = mysql().await;
    let db = "test";
    let (a, b) = (uniq("ga"), uniq("gb"));
    for stmt in [
        format!("CREATE TABLE {a} (id int PRIMARY KEY, x varchar(10) UNIQUE)"),
        format!(
            "CREATE TABLE {b} (k int, j int, a_id int, PRIMARY KEY (j, k), \
             FOREIGN KEY (a_id) REFERENCES {a}(id))"
        ),
    ] {
        d.execute_write(db, &stmt).await.unwrap();
    }
    let all = d.get_schema(db, None).await.unwrap();
    let get = |n: &str| all.objects.iter().find(|o| o.name == n).unwrap();
    let names = |cols: &[manta_core::driver::ColumnInfo]| {
        cols.iter().map(|c| c.name.clone()).collect::<Vec<_>>()
    };
    let (oa, ob) = (get(&a), get(&b));
    assert_eq!(names(&oa.columns), ["id", "x"]);
    assert_eq!(names(&ob.columns), ["k", "j", "a_id"]);
    assert_eq!(oa.indexes.len(), 2, "{:?}", oa.indexes);
    assert!(oa.foreign_keys.is_empty());
    assert!(
        ob.indexes
            .iter()
            .any(|i| i.is_primary && i.columns == ["j", "k"])
    );
    assert_eq!(ob.foreign_keys.len(), 1);
    assert_eq!(ob.foreign_keys[0].columns, ["a_id"]);
    assert_eq!(ob.foreign_keys[0].referenced_table, a);
    assert_eq!(&d.get_schema(db, Some(&b)).await.unwrap().objects[0], ob);
}

// ------------------------------------------------------------- multi-column sort

/// Pages `t` sorted by `grp` ASC then `n` DESC and returns the `id` column.
async fn ids_by_two_keys(d: &Arc<dyn DriverAdapter>, db: &str, t: &str) -> Vec<Value> {
    use manta_core::driver::{SortDirection, SortSpec};
    let page = d
        .fetch_page(
            db,
            PageRequest {
                object: t.to_string(),
                limit: 10,
                offset: 0,
                sort: vec![
                    SortSpec {
                        column: "grp".into(),
                        direction: SortDirection::Asc,
                    },
                    SortSpec {
                        column: "n".into(),
                        direction: SortDirection::Desc,
                    },
                ],
                filter: None,
                include_row_id: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    page.rows.iter().map(|r| r[0].clone()).collect()
}

const SORT_ROWS: &str = "(1,'b',1),(2,'a',1),(3,'b',9),(4,'a',5)";
const SORTED_IDS: [i64; 4] = [4, 2, 3, 1];

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_pages_by_several_sort_keys() {
    let d = pg().await;
    let t = uniq("sort");
    d.execute_write(
        "postgres",
        &format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, grp text, n int); INSERT INTO {t} VALUES {SORT_ROWS}"
        ),
    )
    .await
    .unwrap();
    let ids = ids_by_two_keys(&d, "postgres", &format!("public.{t}")).await;
    d.execute_write("postgres", &format!("DROP TABLE {t}")).await.unwrap();
    assert_eq!(ids, SORTED_IDS.map(Value::Int));
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_pages_by_several_sort_keys() {
    let d = mysql().await;
    let t = uniq("sort");
    for stmt in [
        format!("CREATE TABLE {t} (id int PRIMARY KEY, grp varchar(5), n int)"),
        format!("INSERT INTO {t} VALUES {SORT_ROWS}"),
    ] {
        d.execute_write("test", &stmt).await.unwrap();
    }
    let ids = ids_by_two_keys(&d, "test", &t).await;
    d.execute_write("test", &format!("DROP TABLE {t}")).await.unwrap();
    assert_eq!(ids, SORTED_IDS.map(Value::Int));
}
