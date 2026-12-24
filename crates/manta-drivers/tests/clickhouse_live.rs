//! Live ClickHouse HTTP driver smoke test.
//!
//! Gated on environment variables so default test runs never require network or Docker:
//! - `MANTA_TEST_CLICKHOUSE_PORT` (host `127.0.0.1`, default user `default`)
//! - `MANTA_TEST_CLICKHOUSE_USER` (optional, default `"default"`)
//! - `MANTA_TEST_CLICKHOUSE_PASSWORD` (optional)

use std::sync::Arc;

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{DataModel, DriverAdapter, DriverRegistry, PageRequest, Value};
use manta_drivers::register_builtin_drivers;
use manta_drivers::ssh::SshTunnelManager;

fn ssh_manager() -> Arc<SshTunnelManager> {
    Arc::new(SshTunnelManager::new(
        vec![],
        std::env::temp_dir().join("manta-clickhouse-live-test"),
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

#[cfg(feature = "clickhouse")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_CLICKHOUSE_PORT"]
async fn live_clickhouse_smoke() {
    let port: u16 = std::env::var("MANTA_TEST_CLICKHOUSE_PORT")
        .expect("MANTA_TEST_CLICKHOUSE_PORT must be set")
        .parse()
        .expect("valid TCP port");
    let username =
        std::env::var("MANTA_TEST_CLICKHOUSE_USER").unwrap_or_else(|_| "default".to_string());
    let password = std::env::var("MANTA_TEST_CLICKHOUSE_PASSWORD")
        .ok()
        .filter(|p| !p.is_empty());

    let mut cfg = ConnectionConfig::new("live-clickhouse", EngineKind::ClickHouse, EnvTag::Local);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.username = Some(username);
    cfg.default_database = Some("default".into());
    cfg.tls.enabled = false;
    let secrets = ResolvedSecrets {
        password,
        ..Default::default()
    };

    let driver: Arc<dyn DriverAdapter> = registry()
        .connect(cfg, secrets)
        .await
        .expect("connect to ClickHouse");
    assert_eq!(driver.engine(), EngineKind::ClickHouse);
    let caps = driver.capabilities();
    assert_eq!(caps.data_model, DataModel::Tabular);
    assert!(caps.supports_explain);
    assert!(!caps.supports_cancel);
    assert!(!caps.supports_transactions);
    assert!(!caps.supports_inline_edit);

    let dbs = driver.list_databases().await.expect("list_databases");
    assert!(
        dbs.iter().any(|d| d == "default"),
        "expected 'default' in {dbs:?}"
    );

    let db = uniq("manta_ch_smoke");
    driver
        .execute_write("default", &format!("CREATE DATABASE `{db}`"))
        .await
        .expect("CREATE DATABASE");

    driver
        .execute_write(
            &db,
            "CREATE TABLE `events` ( \
                `id` Int64, \
                `label` String \
             ) ENGINE = MergeTree ORDER BY `id`",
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
    assert_eq!(page.rows[0][0], Value::Int(1));

    let explain = driver
        .execute_read(&db, "EXPLAIN SELECT * FROM `events`", None)
        .await
        .expect("EXPLAIN");
    assert!(!explain.rows.is_empty());

    let rej_write = driver
        .execute_read(&db, "INSERT INTO `events` VALUES (3, 'evil')", None)
        .await
        .unwrap_err();
    assert!(
        matches!(rej_write, MantaError::QueryRejected(_)),
        "expected QueryRejected, got {rej_write:?}"
    );

    let rej_outfile = driver
        .execute_read(&db, "SELECT 1 INTO OUTFILE '/tmp/manta_blocked'", None)
        .await
        .unwrap_err();
    assert!(
        matches!(rej_outfile, MantaError::QueryRejected(_)),
        "expected QueryRejected, got {rej_outfile:?}"
    );

    driver
        .execute_write("default", &format!("DROP DATABASE IF EXISTS `{db}`"))
        .await
        .expect("cleanup DROP DATABASE");
    driver.close().await.expect("close");
}
