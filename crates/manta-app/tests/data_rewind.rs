use std::sync::Arc;

use manta_app::rewind::crypto::RewindKey;
use manta_app::rewind::store::RewindStore;
use manta_app::rewind::{
    DriftState, build_lookup_queries, build_restore_mutations, build_reverse_payload,
    capture_commit_snapshot, evaluate_drift,
};
use manta_app::row_ops::StagedChanges;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, WorktreeKey};
use manta_core::driver::{DriverAdapter, PageRequest, Value};
use manta_drivers::duckdb::DuckDbDriver;
use manta_drivers::mysql::MySqlDriver;
use manta_drivers::postgres::PostgresDriver;
use manta_drivers::sqlite::SqliteDriver;
use manta_drivers::ssh::SshTunnelManager;

fn ssh_manager() -> Arc<SshTunnelManager> {
    Arc::new(SshTunnelManager::new(
        vec![],
        std::env::temp_dir().join("manta-app-rewind-kh"),
    ))
}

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
        password: (!pass.is_empty()).then(|| pass.into()),
        ..Default::default()
    };
    (cfg, secrets)
}

async fn run_rewind_scenario(
    driver: &dyn DriverAdapter,
    engine: EngineKind,
    conn_id: &str,
    db: &str,
    object: &str,
    external_update_sql: &str,
    verify_select_sql: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let rewind_path = dir.path().join("rewind.db");

    let schema = driver
        .get_schema(db, Some(object))
        .await
        .unwrap()
        .objects
        .into_iter()
        .next()
        .expect("table schema");
    let page = driver
        .fetch_page(
            db,
            PageRequest {
                object: object.into(),
                limit: 50,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Stage 2 updates + 1 delete, capture snapshot, commit, and record encrypted.
    let mut staged = StagedChanges::default();
    staged.edits.stage(
        vec![("id".into(), Value::Int(1041))],
        "status",
        Value::Text("cancelled".into()),
    );
    staged.edits.stage(
        vec![("id".into(), Value::Int(1042))],
        "status",
        Value::Text("pending".into()),
    );
    staged.mark_deleted(vec![("id".into(), Value::Int(1043))]);

    let payload = capture_commit_snapshot(engine, &schema, &page, &staged).unwrap();
    let mutations = staged.mutations();
    driver
        .apply_mutations(db, object, &mutations)
        .await
        .unwrap();

    let key = RewindKey::from_bytes([0x5a; 32]);
    let store = RewindStore::open(&rewind_path, key, 10_000);
    let wk = WorktreeKey::new(conn_id, db);
    let snap_id = store.record(&wk, object, engine, &payload, 10_000).unwrap();

    // Verify encrypted at rest: raw rewind.db must not contain plaintext customer email.
    let raw_bytes = std::fs::read(&rewind_path).unwrap();
    assert!(
        !raw_bytes
            .windows(b"dung-secret@acme.vn".len())
            .any(|w| w == b"dung-secret@acme.vn"),
        "plaintext row data leaked into rewind.db"
    );

    // Simulate an external change to row 1042 after our commit.
    driver.execute_write(db, external_update_sql).await.unwrap();

    // Decrypt snapshot and run live drift verification.
    let loaded = store.load_payload(snap_id).unwrap();
    let queries = build_lookup_queries(engine, object, &loaded);
    let mut batches = Vec::new();
    for sql in queries {
        batches.push(driver.execute_read(db, &sql, None).await.unwrap());
    }
    let reviews = evaluate_drift(engine, &loaded, &batches);
    assert_eq!(reviews.len(), 3, "{engine:?}: {reviews:?}");
    assert!(
        reviews[0].drift.is_clean() && reviews[0].selected,
        "{engine:?}: row 1041 drift = {:?}",
        reviews[0].drift
    );
    assert!(
        matches!(reviews[1].drift, DriftState::Drifted { .. }) && !reviews[1].selected,
        "{engine:?}: row 1042 drift = {:?}",
        reviews[1].drift
    );
    assert!(
        reviews[2].drift.is_clean() && reviews[2].selected,
        "{engine:?}: row 1043 drift = {:?}",
        reviews[2].drift
    );

    // Restore selected (Clean) rows and record reverse snapshot.
    let restore_muts = build_restore_mutations(&reviews);
    assert_eq!(restore_muts.len(), 2);
    driver
        .apply_mutations(db, object, &restore_muts)
        .await
        .unwrap();
    if let Some(rev) = build_reverse_payload(&reviews) {
        store.record(&wk, object, engine, &rev, 20_000).unwrap();
    }
    assert_eq!(store.count_for_table(&wk, object, 20_000), 2);

    // Verify DB state: 1041 restored to 'paid', 1042 kept 'refunded' (drifted), 1043 re-inserted.
    let after = driver.execute_read(db, verify_select_sql, None).await.unwrap();
    assert_eq!(after.rows.len(), 3);
    assert_eq!(after.rows[0][2], Value::Text("paid".into()));
    assert_eq!(after.rows[1][2], Value::Text("refunded".into()));
    assert_eq!(after.rows[2][0], Value::Int(1043));
    assert_eq!(after.rows[2][1], Value::Text("dung-secret@acme.vn".into()));
    assert_eq!(after.rows[2][2], Value::Text("pending".into()));
    assert_eq!(after.rows[2][3], Value::Int(890));
}

#[tokio::test]
async fn data_rewind_end_to_end_encrypted_drift_and_restore_on_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("shop.db");
    let mut cfg = ConnectionConfig::new("shop", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(db_path);
    let driver = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();

    driver
        .execute_write(
            "main",
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer TEXT NOT NULL, status TEXT NOT NULL, total INTEGER NOT NULL); \
             INSERT INTO orders VALUES (1041, 'an@acme.vn', 'paid', 450), (1042, 'binh@acme.vn', 'paid', 1200), (1043, 'dung-secret@acme.vn', 'pending', 890);",
        )
        .await
        .unwrap();

    run_rewind_scenario(
        &driver,
        EngineKind::Sqlite,
        &cfg.id,
        "main",
        "orders",
        "UPDATE orders SET status = 'refunded' WHERE id = 1042",
        "SELECT id, customer, status, total FROM orders ORDER BY id",
    )
    .await;
}

#[tokio::test]
async fn data_rewind_end_to_end_encrypted_drift_and_restore_on_duckdb() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("shop.duckdb");
    let mut cfg = ConnectionConfig::new("duck-shop", EngineKind::DuckDb, EnvTag::Local);
    cfg.file_path = Some(db_path);
    let driver = DuckDbDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();

    driver
        .execute_write(
            "main",
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer VARCHAR NOT NULL, status VARCHAR NOT NULL, total INTEGER NOT NULL); \
             INSERT INTO orders VALUES (1041, 'an@acme.vn', 'paid', 450), (1042, 'binh@acme.vn', 'paid', 1200), (1043, 'dung-secret@acme.vn', 'pending', 890);",
        )
        .await
        .unwrap();

    run_rewind_scenario(
        &driver,
        EngineKind::DuckDb,
        &cfg.id,
        "main",
        "orders",
        "UPDATE orders SET status = 'refunded' WHERE id = 1042",
        "SELECT id, customer, status, total FROM orders ORDER BY id",
    )
    .await;
    driver.close().await.unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_data_rewind_end_to_end() {
    let url = std::env::var("MANTA_TEST_PG_URL").expect("MANTA_TEST_PG_URL");
    let (cfg, secrets) = config_from_url(&url, EngineKind::Postgres);
    let db = cfg
        .default_database
        .clone()
        .unwrap_or_else(|| "postgres".into());
    let driver = PostgresDriver::connect(&cfg, &secrets, ssh_manager())
        .await
        .unwrap();
    let tbl = format!("manta_rewind_{}", uuid::Uuid::new_v4().simple());
    let obj = format!("public.{tbl}");
    driver
        .execute_write(
            &db,
            &format!(
                "CREATE TABLE public.\"{tbl}\" (id INT PRIMARY KEY, customer TEXT NOT NULL, status TEXT NOT NULL, total INT NOT NULL)"
            ),
        )
        .await
        .unwrap();
    driver
        .execute_write(
            &db,
            &format!(
                "INSERT INTO public.\"{tbl}\" VALUES (1041, 'an@acme.vn', 'paid', 450), (1042, 'binh@acme.vn', 'paid', 1200), (1043, 'dung-secret@acme.vn', 'pending', 890)"
            ),
        )
        .await
        .unwrap();

    run_rewind_scenario(
        &driver,
        EngineKind::Postgres,
        &cfg.id,
        &db,
        &obj,
        &format!("UPDATE public.\"{tbl}\" SET status = 'refunded' WHERE id = 1042"),
        &format!("SELECT id, customer, status, total FROM public.\"{tbl}\" ORDER BY id"),
    )
    .await;

    driver
        .execute_write(&db, &format!("DROP TABLE IF EXISTS public.\"{tbl}\""))
        .await
        .unwrap();
    driver.close().await.unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_or_mariadb_data_rewind_end_to_end() {
    let url = std::env::var("MANTA_TEST_MYSQL_URL").expect("MANTA_TEST_MYSQL_URL");
    let engine = match std::env::var("MANTA_TEST_MYSQL_ENGINE").as_deref() {
        Ok("mariadb") => EngineKind::MariaDb,
        _ => EngineKind::MySql,
    };
    let (cfg, secrets) = config_from_url(&url, engine);
    let db = cfg
        .default_database
        .clone()
        .unwrap_or_else(|| "test".into());
    let driver = MySqlDriver::connect(&cfg, &secrets, ssh_manager())
        .await
        .unwrap();
    let tbl = format!("manta_rewind_{}", uuid::Uuid::new_v4().simple());
    driver
        .execute_write(
            &db,
            &format!(
                "CREATE TABLE `{tbl}` (id INT PRIMARY KEY, customer VARCHAR(64) NOT NULL, status VARCHAR(32) NOT NULL, total INT NOT NULL)"
            ),
        )
        .await
        .unwrap();
    driver
        .execute_write(
            &db,
            &format!(
                "INSERT INTO `{tbl}` VALUES (1041, 'an@acme.vn', 'paid', 450), (1042, 'binh@acme.vn', 'paid', 1200), (1043, 'dung-secret@acme.vn', 'pending', 890)"
            ),
        )
        .await
        .unwrap();

    run_rewind_scenario(
        &driver,
        engine,
        &cfg.id,
        &db,
        &tbl,
        &format!("UPDATE `{tbl}` SET status = 'refunded' WHERE id = 1042"),
        &format!("SELECT id, customer, status, total FROM `{tbl}` ORDER BY id"),
    )
    .await;

    driver
        .execute_write(&db, &format!("DROP TABLE IF EXISTS `{tbl}`"))
        .await
        .unwrap();
    driver.close().await.unwrap();
}
