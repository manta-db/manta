//! Wave 2 HTTP distributed / real-time OLAP driver tests (`Trino`, `Presto`, `Druid`, `Pinot`).
//!
//! Unit tests always run without network. Live smoke tests are `#[ignore]` and gated on
//! environment variables:
//! - `MANTA_TEST_TRINO_PORT` (host `127.0.0.1`, optional `MANTA_TEST_TRINO_USER` / `MANTA_TEST_TRINO_PASSWORD`)
//! - `MANTA_TEST_PRESTO_PORT` (host `127.0.0.1`, optional `MANTA_TEST_PRESTO_USER` / `MANTA_TEST_PRESTO_PASSWORD`)
//! - `MANTA_TEST_DRUID_PORT` (host `127.0.0.1`, optional `MANTA_TEST_DRUID_USER` / `MANTA_TEST_DRUID_PASSWORD`)
//! - `MANTA_TEST_PINOT_PORT` (host `127.0.0.1`, optional `MANTA_TEST_PINOT_CONTROLLER_URL` / `MANTA_TEST_PINOT_TOKEN`)

use std::sync::Arc;

use manta_core::MantaError;
use manta_core::connection::{
    ConnectionConfig, EngineKind, EngineOptions, EnvTag, HttpAuthMode, ResolvedSecrets,
};
use manta_core::driver::{DataModel, DriverAdapter, DriverRegistry, PageRequest, Value};
use manta_drivers::register_builtin_drivers;
use manta_drivers::sql_util::{build_page_sql_in, quote_ident};
use manta_drivers::ssh::SshTunnelManager;

fn ssh_manager() -> Arc<SshTunnelManager> {
    Arc::new(SshTunnelManager::new(
        vec![],
        std::env::temp_dir().join("manta-wave2-http-olap-test"),
    ))
}

fn registry() -> DriverRegistry {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, ssh_manager());
    reg
}

#[test]
fn wave2_http_olap_engines_are_registered_with_expected_sql_quoting() {
    let reg = registry();

    #[cfg(feature = "trino")]
    assert!(reg.supports(EngineKind::Trino));
    #[cfg(feature = "presto")]
    assert!(reg.supports(EngineKind::Presto));
    #[cfg(feature = "druid")]
    assert!(reg.supports(EngineKind::Druid));
    #[cfg(feature = "pinot")]
    assert!(reg.supports(EngineKind::Pinot));

    for engine in [
        EngineKind::Trino,
        EngineKind::Presto,
        EngineKind::Druid,
        EngineKind::Pinot,
    ] {
        assert_eq!(quote_ident(engine, "events"), r#""events""#, "{engine:?}");
    }

    let req = PageRequest {
        object: "events".into(),
        limit: 25,
        offset: 50,
        sort: Vec::new(),
        filter: None,
        include_row_id: false,
        ..Default::default()
    };

    for engine in [EngineKind::Trino, EngineKind::Presto] {
        let (page, count) = build_page_sql_in(engine, Some("default"), &req);
        assert_eq!(
            page,
            r#"SELECT * FROM "default"."events" LIMIT 25 OFFSET 50"#,
            "{engine:?}"
        );
        assert_eq!(
            count,
            r#"SELECT COUNT(*) FROM "default"."events""#,
            "{engine:?}"
        );
    }

    for engine in [EngineKind::Druid, EngineKind::Pinot] {
        let (page, count) = build_page_sql_in(engine, None, &req);
        assert_eq!(
            page,
            r#"SELECT * FROM "events" LIMIT 25 OFFSET 50"#,
            "{engine:?}"
        );
        assert_eq!(count, r#"SELECT COUNT(*) FROM "events""#, "{engine:?}");
    }
}

#[cfg(any(feature = "trino", feature = "presto"))]
async fn run_trino_presto_smoke(
    engine: EngineKind,
    port_env: &str,
    user_env: &str,
    pw_env: &str,
) {
    let port: u16 = std::env::var(port_env)
        .unwrap_or_else(|_| panic!("{port_env} must be set"))
        .parse()
        .expect("valid TCP port");
    let password = std::env::var(pw_env).ok().filter(|p| !p.is_empty());
    let auth_mode = if password.is_some() {
        HttpAuthMode::Basic
    } else {
        HttpAuthMode::None
    };

    let mut cfg = ConnectionConfig::new("live-trino-presto", engine, EnvTag::Local);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.username = Some(std::env::var(user_env).unwrap_or_else(|_| "manta".to_string()));
    cfg.tls.enabled = false;
    cfg.engine_options = Some(EngineOptions::TrinoPresto {
        catalog: Some("system".into()),
        schema: Some("runtime".into()),
        auth_mode,
    });
    let secrets = ResolvedSecrets {
        password,
        ..Default::default()
    };

    let driver: Arc<dyn DriverAdapter> = registry()
        .connect(cfg, secrets)
        .await
        .expect("connect to Trino/Presto");
    assert_eq!(driver.engine(), engine);
    let caps = driver.capabilities();
    assert_eq!(caps.data_model, DataModel::Tabular);
    assert!(caps.supports_schemas);
    assert!(!caps.supports_transactions);
    assert!(caps.supports_explain);
    assert!(caps.supports_cancel);
    assert!(!caps.supports_inline_edit);

    let catalogs = driver.list_databases().await.expect("list_databases");
    assert!(!catalogs.is_empty(), "expected at least one catalog");

    let res = driver
        .execute_read("system", "SELECT 1 AS ok", None)
        .await
        .expect("execute_read SELECT 1");
    assert_eq!(res.rows, vec![vec![Value::Int(1)]]);

    let explain = driver
        .execute_read("system", "EXPLAIN SELECT 1", None)
        .await
        .expect("EXPLAIN");
    assert!(!explain.rows.is_empty());

    let explain_analyze = driver
        .execute_read("system", "EXPLAIN ANALYZE SELECT 1", None)
        .await
        .expect("EXPLAIN ANALYZE");
    assert!(!explain_analyze.rows.is_empty());

    let nodes = driver
        .execute_read("system", "SELECT node_version FROM system.runtime.nodes", None)
        .await
        .expect("system.runtime.nodes");
    assert!(!nodes.rows.is_empty());

    let rej_write = driver
        .execute_read("system", "INSERT INTO t VALUES (1)", None)
        .await
        .unwrap_err();
    assert!(matches!(rej_write, MantaError::QueryRejected(_)), "{rej_write:?}");

    let rej_kill = driver
        .execute_read("system", "CALL system.runtime.kill_query('q1')", None)
        .await
        .unwrap_err();
    assert!(matches!(rej_kill, MantaError::QueryRejected(_)), "{rej_kill:?}");

    driver.close().await.expect("close");
}

#[cfg(feature = "trino")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_TRINO_PORT"]
async fn live_trino_smoke() {
    run_trino_presto_smoke(
        EngineKind::Trino,
        "MANTA_TEST_TRINO_PORT",
        "MANTA_TEST_TRINO_USER",
        "MANTA_TEST_TRINO_PASSWORD",
    )
    .await;
}

#[cfg(feature = "presto")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_PRESTO_PORT"]
async fn live_presto_smoke() {
    run_trino_presto_smoke(
        EngineKind::Presto,
        "MANTA_TEST_PRESTO_PORT",
        "MANTA_TEST_PRESTO_USER",
        "MANTA_TEST_PRESTO_PASSWORD",
    )
    .await;
}

#[cfg(feature = "druid")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_DRUID_PORT"]
async fn live_druid_smoke() {
    let port: u16 = std::env::var("MANTA_TEST_DRUID_PORT")
        .expect("MANTA_TEST_DRUID_PORT must be set")
        .parse()
        .expect("valid TCP port");
    let password = std::env::var("MANTA_TEST_DRUID_PASSWORD")
        .ok()
        .filter(|p| !p.is_empty());
    let auth_mode = if password.is_some() {
        HttpAuthMode::Basic
    } else {
        HttpAuthMode::None
    };

    let mut cfg = ConnectionConfig::new("live-druid", EngineKind::Druid, EnvTag::Local);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.username = std::env::var("MANTA_TEST_DRUID_USER")
        .ok()
        .filter(|u| !u.is_empty());
    cfg.tls.enabled = false;
    cfg.engine_options = Some(EngineOptions::Druid { auth_mode });
    let secrets = ResolvedSecrets {
        password,
        ..Default::default()
    };

    let driver: Arc<dyn DriverAdapter> = registry()
        .connect(cfg, secrets)
        .await
        .expect("connect to Druid");
    assert_eq!(driver.engine(), EngineKind::Druid);
    let caps = driver.capabilities();
    assert_eq!(caps.data_model, DataModel::Tabular);
    assert!(!caps.supports_schemas);
    assert!(!caps.supports_transactions);
    assert!(caps.supports_explain);
    assert!(caps.supports_cancel);
    assert!(!caps.supports_inline_edit);

    let dbs = driver.list_databases().await.expect("list_databases");
    assert!(!dbs.is_empty());

    let res = driver
        .execute_read("druid", "SELECT 1 AS ok", None)
        .await
        .expect("execute_read SELECT 1");
    assert_eq!(res.rows, vec![vec![Value::Int(1)]]);

    let explain = driver
        .execute_read("druid", "EXPLAIN PLAN FOR SELECT 1", None)
        .await
        .expect("EXPLAIN PLAN FOR");
    assert!(!explain.rows.is_empty());

    let servers = driver
        .execute_read("druid", "SELECT COUNT(*) FROM sys.servers", None)
        .await
        .expect("sys.servers");
    assert!(!servers.rows.is_empty());

    let rej_extern = driver
        .execute_read("druid", "SELECT * FROM TABLE(EXTERN('{}', '{}', '[]'))", None)
        .await
        .unwrap_err();
    assert!(matches!(rej_extern, MantaError::QueryRejected(_)), "{rej_extern:?}");

    driver.close().await.expect("close");
}

#[cfg(feature = "pinot")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_PINOT_PORT"]
async fn live_pinot_smoke() {
    let port: u16 = std::env::var("MANTA_TEST_PINOT_PORT")
        .expect("MANTA_TEST_PINOT_PORT must be set")
        .parse()
        .expect("valid TCP port");
    let controller_url = std::env::var("MANTA_TEST_PINOT_CONTROLLER_URL")
        .ok()
        .filter(|u| !u.is_empty());
    let token = std::env::var("MANTA_TEST_PINOT_TOKEN")
        .ok()
        .filter(|t| !t.is_empty());
    let auth_mode = if token.is_some() {
        HttpAuthMode::BearerToken
    } else {
        HttpAuthMode::None
    };

    let mut cfg = ConnectionConfig::new("live-pinot", EngineKind::Pinot, EnvTag::Local);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.tls.enabled = false;
    cfg.engine_options = Some(EngineOptions::Pinot {
        controller_url,
        auth_mode,
    });
    let secrets = ResolvedSecrets {
        access_token: token,
        ..Default::default()
    };

    let driver: Arc<dyn DriverAdapter> = registry()
        .connect(cfg, secrets)
        .await
        .expect("connect to Pinot");
    assert_eq!(driver.engine(), EngineKind::Pinot);
    let caps = driver.capabilities();
    assert_eq!(caps.data_model, DataModel::Tabular);
    assert!(!caps.supports_schemas);
    assert!(!caps.supports_transactions);
    assert!(caps.supports_explain);
    assert!(!caps.supports_cancel);
    assert!(!caps.supports_inline_edit);

    let dbs = driver.list_databases().await.expect("list_databases");
    assert!(!dbs.is_empty());
    let schema = driver.get_schema(&dbs[0], None).await.expect("get_schema");
    let table = schema
        .objects
        .first()
        .map(|o| o.name.as_str())
        .unwrap_or("baseballStats");
    let quoted_table = quote_ident(EngineKind::Pinot, table);

    let select_sql = format!("SELECT 1 AS ok FROM {quoted_table} LIMIT 1");
    let res = driver
        .execute_read(&dbs[0], &select_sql, None)
        .await
        .expect("execute_read SELECT 1 FROM table");
    assert!(!res.columns.is_empty());
    if let Some(first_row) = res.rows.first() {
        assert_eq!(first_row, &vec![Value::Int(1)]);
    }

    let explain_sql = format!("EXPLAIN PLAN FOR SELECT * FROM {quoted_table} LIMIT 1");
    let explain = driver
        .execute_read(&dbs[0], &explain_sql, None)
        .await
        .expect("EXPLAIN PLAN FOR");
    assert!(!explain.rows.is_empty());

    let rej_write = driver
        .execute_read(&dbs[0], "INSERT INTO events VALUES (1)", None)
        .await
        .unwrap_err();
    assert!(matches!(rej_write, MantaError::QueryRejected(_)), "{rej_write:?}");

    driver.close().await.expect("close");
}
