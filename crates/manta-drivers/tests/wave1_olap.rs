//! Wave 1 OLAP/MPP driver tests (`Redshift`, `Doris`, `StarRocks`, `QuestDb`).
//!
//! Unit tests always run without network. Live smoke tests are `#[ignore]` and gated on
//! environment variables:
//! - `MANTA_TEST_REDSHIFT_URL` (`redshift://user:pass@host:5439/dev`)
//! - `MANTA_TEST_DORIS_PORT` (host `127.0.0.1`, default user `root`, optional `MANTA_TEST_DORIS_PASSWORD`)
//! - `MANTA_TEST_STARROCKS_PORT` (host `127.0.0.1`, default user `root`, optional `MANTA_TEST_STARROCKS_PASSWORD`)
//! - `MANTA_TEST_QUESTDB_PORT` (host `127.0.0.1`, default user `admin` / `quest`)

use std::sync::Arc;

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{DataModel, DriverAdapter, DriverRegistry, PageRequest, Value};
use manta_drivers::register_builtin_drivers;
use manta_drivers::sql_util::{build_page_sql_in, quote_ident};
use manta_drivers::ssh::SshTunnelManager;

fn ssh_manager() -> Arc<SshTunnelManager> {
    Arc::new(SshTunnelManager::new(
        vec![],
        std::env::temp_dir().join("manta-wave1-olap-test"),
    ))
}

fn registry() -> DriverRegistry {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, ssh_manager());
    reg
}

fn uniq(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

#[test]
fn wave1_olap_engines_are_registered_with_expected_sql_quoting() {
    let reg = registry();

    #[cfg(feature = "redshift")]
    assert!(reg.supports(EngineKind::Redshift));
    #[cfg(feature = "doris")]
    assert!(reg.supports(EngineKind::Doris));
    #[cfg(feature = "starrocks")]
    assert!(reg.supports(EngineKind::StarRocks));
    #[cfg(feature = "questdb")]
    assert!(reg.supports(EngineKind::QuestDb));

    assert_eq!(quote_ident(EngineKind::Redshift, "events"), r#""events""#);
    assert_eq!(quote_ident(EngineKind::QuestDb, "events"), r#""events""#);
    assert_eq!(quote_ident(EngineKind::Doris, "events"), "`events`");
    assert_eq!(quote_ident(EngineKind::StarRocks, "events"), "`events`");

    let req = PageRequest {
        object: "events".into(),
        limit: 25,
        offset: 50,
        sort: Vec::new(),
        filter: None,
        include_row_id: false,
        ..Default::default()
    };
    let (rs_page, rs_count) = build_page_sql_in(EngineKind::Redshift, Some("public"), &req);
    assert_eq!(
        rs_page,
        r#"SELECT * FROM "public"."events" LIMIT 25 OFFSET 50"#
    );
    assert_eq!(rs_count, r#"SELECT COUNT(*) FROM "public"."events""#);

    let (dr_page, dr_count) = build_page_sql_in(EngineKind::Doris, None, &req);
    assert_eq!(dr_page, "SELECT * FROM `events` LIMIT 25 OFFSET 50");
    assert_eq!(dr_count, "SELECT COUNT(*) FROM `events`");

    #[cfg(feature = "redshift")]
    {
        let (cfg, _) = config_from_pg_url(
            "redshift://u:p@rs.us-east-1.redshift.amazonaws.com:5439/analytics?sslmode=require",
            EngineKind::Redshift,
        );
        assert_eq!(cfg.default_database.as_deref(), Some("analytics"));
        assert_eq!(cfg.port, Some(5439));
        let (cfg_no_db, _) = config_from_pg_url(
            "redshift://u:p@rs.us-east-1.redshift.amazonaws.com:5439?sslmode=require",
            EngineKind::Redshift,
        );
        assert_eq!(cfg_no_db.host.as_deref(), Some("rs.us-east-1.redshift.amazonaws.com"));
        assert_eq!(cfg_no_db.default_database.as_deref(), Some("dev"));
    }
}

#[cfg(feature = "redshift")]
fn config_from_pg_url(url: &str, engine: EngineKind) -> (ConnectionConfig, ResolvedSecrets) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (auth, hostdb_raw) = rest.split_once('@').expect("user:pass@host:port/db");
    let hostdb = hostdb_raw.split_once('?').map_or(hostdb_raw, |(h, _)| h);
    let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
    let (hostport, db) = hostdb.split_once('/').unwrap_or((hostdb, "dev"));
    let (host, port) = hostport
        .split_once(':')
        .map(|(h, p)| (h, p.parse::<u16>().expect("valid port")))
        .unwrap_or((hostport, engine.spec().default_port.unwrap_or(5439)));

    let mut cfg = ConnectionConfig::new("live-redshift", engine, EnvTag::Local);
    cfg.host = Some(host.into());
    cfg.port = Some(port);
    cfg.username = Some(user.into());
    cfg.default_database = (!db.is_empty()).then(|| db.to_string());
    let secrets = ResolvedSecrets {
        password: (!pass.is_empty()).then(|| pass.to_string()),
        ..Default::default()
    };
    (cfg, secrets)
}

#[cfg(feature = "redshift")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_REDSHIFT_URL"]
async fn live_redshift_smoke() {
    let url = std::env::var("MANTA_TEST_REDSHIFT_URL")
        .expect("MANTA_TEST_REDSHIFT_URL must be set to run live_redshift_smoke");
    let (cfg, secrets) = config_from_pg_url(&url, EngineKind::Redshift);
    let db = cfg.default_database.clone().unwrap_or_else(|| "dev".into());

    let driver = registry()
        .connect(cfg, secrets)
        .await
        .expect("connect to Redshift");
    assert_eq!(driver.engine(), EngineKind::Redshift);
    let caps = driver.capabilities();
    assert_eq!(caps.data_model, DataModel::Tabular);
    assert!(caps.supports_schemas);
    assert!(caps.supports_transactions);
    assert!(!caps.supports_inline_edit);

    let dbs = driver.list_databases().await.expect("list_databases");
    assert!(!dbs.is_empty());

    let res = driver
        .execute_read(&db, "SELECT 1 AS ok", None)
        .await
        .expect("execute_read SELECT 1");
    assert_eq!(res.rows, vec![vec![Value::Int(1)]]);

    let rej = driver
        .execute_read(&db, "UNLOAD ('SELECT 1') TO 's3://bucket/x'", None)
        .await
        .unwrap_err();
    assert!(matches!(rej, MantaError::QueryRejected(_)), "{rej:?}");

    driver.close().await.expect("close");
}

#[cfg(any(feature = "doris", feature = "starrocks"))]
async fn run_olap_mysql_smoke(engine: EngineKind, port_env: &str, pw_env: &str) {
    let port: u16 = std::env::var(port_env)
        .unwrap_or_else(|_| panic!("{port_env} must be set"))
        .parse()
        .expect("valid TCP port");
    let mut cfg = ConnectionConfig::new("live-olap-mysql", engine, EnvTag::Local);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.username = Some("root".into());
    cfg.tls.enabled = false;
    let secrets = ResolvedSecrets {
        password: std::env::var(pw_env).ok().filter(|p| !p.is_empty()),
        ..Default::default()
    };

    let driver: Arc<dyn DriverAdapter> = registry()
        .connect(cfg, secrets)
        .await
        .expect("connect to OLAP MySQL engine");
    assert_eq!(driver.engine(), engine);
    assert!(!driver.capabilities().supports_inline_edit);
    assert!(driver.capabilities().supports_cancel);

    let db = uniq("manta_smoke");
    driver
        .execute_write("", &format!("CREATE DATABASE `{db}`"))
        .await
        .expect("CREATE DATABASE");

    let dbs = driver.list_databases().await.expect("list_databases");
    assert!(dbs.iter().any(|d| d == &db), "missing {db} in {dbs:?}");

    driver
        .execute_write(
            &db,
            "CREATE TABLE `events` ( \
                `id` BIGINT NOT NULL, \
                `label` VARCHAR(64) NULL \
             ) \
             UNIQUE KEY (`id`) \
             DISTRIBUTED BY HASH(`id`) BUCKETS 1 \
             PROPERTIES (\"replication_num\" = \"1\")",
        )
        .await
        .expect("CREATE TABLE");
    driver
        .execute_write(&db, "INSERT INTO `events` VALUES (1, 'alpha'), (2, 'beta')")
        .await
        .expect("INSERT");

    let schema = driver
        .get_schema(&db, Some("events"))
        .await
        .expect("get_schema");
    assert_eq!(schema.objects.len(), 1);
    assert_eq!(schema.objects[0].columns.len(), 2);

    let page = driver
        .fetch_page(
            &db,
            PageRequest {
                object: "events".into(),
                limit: 1,
                offset: 0,
                sort: Vec::new(),
                filter: None,
                include_row_id: false,
                ..Default::default()
            },
        )
        .await
        .expect("fetch_page");
    assert_eq!(page.rows.len(), 1);

    let explain = driver
        .execute_read(&db, "EXPLAIN SELECT * FROM `events`", None)
        .await
        .expect("EXPLAIN");
    assert!(!explain.rows.is_empty());

    let rej_write = driver
        .execute_read(&db, "INSERT INTO `events` VALUES (3, 'evil')", None)
        .await
        .unwrap_err();
    assert!(matches!(rej_write, MantaError::QueryRejected(_)));

    let rej_s3 = driver
        .execute_read(&db, "SELECT * FROM s3('uri' = 's3://b/k')", None)
        .await
        .unwrap_err();
    assert!(matches!(rej_s3, MantaError::QueryRejected(_)));

    driver
        .execute_write("", &format!("DROP DATABASE IF EXISTS `{db}`"))
        .await
        .expect("cleanup DROP DATABASE");
    driver.close().await.expect("close");
}

#[cfg(feature = "doris")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_DORIS_PORT"]
async fn live_doris_smoke() {
    run_olap_mysql_smoke(
        EngineKind::Doris,
        "MANTA_TEST_DORIS_PORT",
        "MANTA_TEST_DORIS_PASSWORD",
    )
    .await;
}

#[cfg(feature = "starrocks")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_STARROCKS_PORT"]
async fn live_starrocks_smoke() {
    run_olap_mysql_smoke(
        EngineKind::StarRocks,
        "MANTA_TEST_STARROCKS_PORT",
        "MANTA_TEST_STARROCKS_PASSWORD",
    )
    .await;
}

#[cfg(feature = "questdb")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_QUESTDB_PORT"]
async fn live_questdb_smoke() {
    let port: u16 = std::env::var("MANTA_TEST_QUESTDB_PORT")
        .expect("MANTA_TEST_QUESTDB_PORT must be set")
        .parse()
        .expect("valid TCP port");
    let mut cfg = ConnectionConfig::new("live-questdb", EngineKind::QuestDb, EnvTag::Local);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.username = Some(
        std::env::var("MANTA_TEST_QUESTDB_USER").unwrap_or_else(|_| "admin".to_string()),
    );
    cfg.default_database = Some("qdb".into());
    let secrets = ResolvedSecrets {
        password: Some(
            std::env::var("MANTA_TEST_QUESTDB_PASSWORD").unwrap_or_else(|_| "quest".to_string()),
        ),
        ..Default::default()
    };

    let driver = registry()
        .connect(cfg, secrets)
        .await
        .expect("connect to QuestDB");
    assert_eq!(driver.engine(), EngineKind::QuestDb);
    assert!(!driver.capabilities().supports_transactions);
    assert!(!driver.capabilities().supports_cancel);
    assert!(!driver.capabilities().supports_inline_edit);

    assert_eq!(driver.list_databases().await.unwrap(), ["qdb"]);

    let tbl = uniq("manta_qd");
    driver
        .execute_write(
            "qdb",
            &format!(
                "CREATE TABLE \"{tbl}\" (\"sym\" SYMBOL, \"val\" DOUBLE, \"ts\" TIMESTAMP) \
                 TIMESTAMP(\"ts\") PARTITION BY DAY"
            ),
        )
        .await
        .expect("CREATE TABLE");
    driver
        .execute_write(
            "qdb",
            &format!(
                "INSERT INTO \"{tbl}\" (\"sym\", \"val\", \"ts\") VALUES \
                 ('AAPL', 180.5, '2026-01-01T00:00:00.000000Z'), \
                 ('MSFT', 410.0, '2026-01-01T00:01:00.000000Z')"
            ),
        )
        .await
        .expect("INSERT");

    let schema = driver.get_schema("qdb", Some(&tbl)).await.expect("get_schema");
    assert_eq!(schema.objects.len(), 1);
    assert_eq!(schema.objects[0].columns.len(), 3);

    let page = driver
        .fetch_page(
            "qdb",
            PageRequest {
                object: tbl.clone(),
                limit: 1,
                offset: 1,
                sort: Vec::new(),
                filter: None,
                include_row_id: false,
                ..Default::default()
            },
        )
        .await
        .expect("fetch_page");
    assert_eq!(page.rows.len(), 1);

    let explain = driver
        .execute_read("qdb", &format!("EXPLAIN SELECT * FROM \"{tbl}\""), None)
        .await
        .expect("EXPLAIN");
    assert!(!explain.rows.is_empty());

    let rej_write = driver
        .execute_read(
            "qdb",
            &format!("INSERT INTO \"{tbl}\" VALUES ('X', 1.0, '2026-01-01T00:02:00Z')"),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(rej_write, MantaError::QueryRejected(_)));

    let rej_backup = driver
        .execute_read("qdb", &format!("SELECT backup('{tbl}')"), None)
        .await
        .unwrap_err();
    assert!(matches!(rej_backup, MantaError::QueryRejected(_)));

    driver
        .execute_write("qdb", &format!("DROP TABLE IF EXISTS \"{tbl}\""))
        .await
        .expect("cleanup DROP TABLE");
    driver.close().await.expect("close");
}
