//! Wave 3 cloud data warehouse driver tests (`Snowflake`, `BigQuery`, `Databricks`, `Athena`).
//!
//! Unit tests always run without network. Live smoke tests are `#[ignore]` and gated on
//! environment variables:
//! - Snowflake: `MANTA_TEST_SNOWFLAKE_ACCOUNT`, `MANTA_TEST_SNOWFLAKE_TOKEN` (optional `MANTA_TEST_SNOWFLAKE_WAREHOUSE`, `MANTA_TEST_SNOWFLAKE_DATABASE`, `MANTA_TEST_SNOWFLAKE_ROLE`, `MANTA_TEST_SNOWFLAKE_SCHEMA`)
//! - BigQuery: `MANTA_TEST_BIGQUERY_PROJECT_ID` (optional `MANTA_TEST_BIGQUERY_LOCATION`, `MANTA_TEST_BIGQUERY_SA_JSON`, `MANTA_TEST_BIGQUERY_SA_PATH`; uses Google ADC if neither SA var is set)
//! - Databricks: `MANTA_TEST_DATABRICKS_HOST`, `MANTA_TEST_DATABRICKS_HTTP_PATH`, `MANTA_TEST_DATABRICKS_TOKEN` (optional `MANTA_TEST_DATABRICKS_CATALOG`, `MANTA_TEST_DATABRICKS_SCHEMA`)
//! - Athena: `MANTA_TEST_ATHENA_REGION`, `MANTA_TEST_ATHENA_S3_OUTPUT` (optional `MANTA_TEST_ATHENA_WORKGROUP`, `MANTA_TEST_ATHENA_CATALOG`, `MANTA_TEST_ATHENA_PROFILE`)

use std::path::PathBuf;
use std::sync::Arc;

use manta_core::MantaError;
use manta_core::connection::{
    AwsAuthMode, BigQueryAuthMode, ConnectionConfig, DatabricksAuthMode, EngineKind,
    EngineOptions, EnvTag, ResolvedSecrets, SnowflakeAuthMode,
};
use manta_core::driver::{DataModel, DriverAdapter, DriverRegistry, PageRequest, Value};
use manta_drivers::register_builtin_drivers;
use manta_drivers::sql_util::{build_page_sql_in, quote_ident};
use manta_drivers::ssh::SshTunnelManager;

fn ssh_manager() -> Arc<SshTunnelManager> {
    Arc::new(SshTunnelManager::new(
        vec![],
        std::env::temp_dir().join("manta-wave3-cloud-test"),
    ))
}

fn registry() -> DriverRegistry {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, ssh_manager());
    reg
}

#[test]
fn wave3_cloud_engines_are_registered_with_expected_sql_quoting() {
    let reg = registry();

    #[cfg(feature = "snowflake")]
    assert!(reg.supports(EngineKind::Snowflake));
    #[cfg(feature = "bigquery")]
    assert!(reg.supports(EngineKind::BigQuery));
    #[cfg(feature = "databricks")]
    assert!(reg.supports(EngineKind::Databricks));
    #[cfg(feature = "athena")]
    assert!(reg.supports(EngineKind::Athena));

    assert_eq!(quote_ident(EngineKind::Snowflake, "ORDERS"), r#""ORDERS""#);
    assert_eq!(quote_ident(EngineKind::BigQuery, "orders"), "`orders`");
    assert_eq!(quote_ident(EngineKind::Databricks, "orders"), "`orders`");
    assert_eq!(quote_ident(EngineKind::Athena, "orders"), r#""orders""#);

    let req = PageRequest {
        object: "events".into(),
        limit: 25,
        offset: 50,
        sort: Vec::new(),
        filter: None,
        include_row_id: false,
        ..Default::default()
    };

    let (sf_page, _) = build_page_sql_in(EngineKind::Snowflake, Some("PUBLIC"), &req);
    assert_eq!(sf_page, r#"SELECT * FROM "PUBLIC"."events" LIMIT 25 OFFSET 50"#);

    let (bq_page, _) = build_page_sql_in(EngineKind::BigQuery, None, &req);
    assert_eq!(bq_page, "SELECT * FROM `events` LIMIT 25 OFFSET 50");

    let (db_page, _) = build_page_sql_in(EngineKind::Databricks, Some("default"), &req);
    assert_eq!(db_page, "SELECT * FROM `default`.`events` LIMIT 25 OFFSET 50");

    let (at_page, _) = build_page_sql_in(EngineKind::Athena, None, &req);
    assert_eq!(at_page, r#"SELECT * FROM "events" LIMIT 25 OFFSET 50"#);
}

#[cfg(feature = "snowflake")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_SNOWFLAKE_ACCOUNT and MANTA_TEST_SNOWFLAKE_TOKEN"]
async fn live_snowflake_smoke() {
    let account = std::env::var("MANTA_TEST_SNOWFLAKE_ACCOUNT").expect("MANTA_TEST_SNOWFLAKE_ACCOUNT");
    let token = std::env::var("MANTA_TEST_SNOWFLAKE_TOKEN").expect("MANTA_TEST_SNOWFLAKE_TOKEN");
    let database = std::env::var("MANTA_TEST_SNOWFLAKE_DATABASE").ok();

    let mut cfg = ConnectionConfig::new("live-snowflake", EngineKind::Snowflake, EnvTag::Staging);
    cfg.default_database = database.clone();
    cfg.engine_options = Some(EngineOptions::Snowflake {
        account,
        warehouse: std::env::var("MANTA_TEST_SNOWFLAKE_WAREHOUSE").ok(),
        role: std::env::var("MANTA_TEST_SNOWFLAKE_ROLE").ok(),
        schema: std::env::var("MANTA_TEST_SNOWFLAKE_SCHEMA").ok(),
        auth_mode: SnowflakeAuthMode::Pat,
        oauth_client_id: None,
        oauth_redirect_port: None,
        oauth_scope: None,
    });
    let secrets = ResolvedSecrets {
        access_token: Some(token),
        ..Default::default()
    };

    let driver: Arc<dyn DriverAdapter> = registry().connect(cfg, secrets).await.expect("connect");
    assert_eq!(driver.engine(), EngineKind::Snowflake);
    assert_eq!(driver.capabilities().data_model, DataModel::Tabular);

    let db = database.as_deref().unwrap_or("");
    let res = driver.execute_read(db, "SELECT 1 AS ok", None).await.expect("SELECT 1");
    assert_eq!(res.rows, vec![vec![Value::Int(1)]]);

    let rej = driver
        .execute_read(db, "SELECT SYSTEM$CANCEL_QUERY('q1')", None)
        .await
        .unwrap_err();
    assert!(matches!(rej, MantaError::QueryRejected(_)), "{rej:?}");

    driver.close().await.expect("close");
}

#[cfg(feature = "bigquery")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_BIGQUERY_PROJECT_ID"]
async fn live_bigquery_smoke() {
    let project_id =
        std::env::var("MANTA_TEST_BIGQUERY_PROJECT_ID").expect("MANTA_TEST_BIGQUERY_PROJECT_ID");
    let sa_json = std::env::var("MANTA_TEST_BIGQUERY_SA_JSON").ok().filter(|s| !s.is_empty());
    let sa_path = std::env::var("MANTA_TEST_BIGQUERY_SA_PATH")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let auth_mode = if sa_json.is_some() || sa_path.is_some() {
        BigQueryAuthMode::ServiceAccountJson
    } else {
        BigQueryAuthMode::GoogleAdc
    };

    let mut cfg = ConnectionConfig::new("live-bigquery", EngineKind::BigQuery, EnvTag::Staging);
    cfg.engine_options = Some(EngineOptions::BigQuery {
        project_id,
        location: std::env::var("MANTA_TEST_BIGQUERY_LOCATION").ok(),
        auth_mode,
        service_account_path: sa_path,
        oauth_client_id: None,
        max_bytes_billed: Some(100 * 1024 * 1024),
    });
    let secrets = ResolvedSecrets {
        service_account_json: sa_json,
        ..Default::default()
    };

    let driver: Arc<dyn DriverAdapter> = registry().connect(cfg, secrets).await.expect("connect");
    assert_eq!(driver.engine(), EngineKind::BigQuery);

    let res = driver.execute_read("", "SELECT 1 AS ok", None).await.expect("SELECT 1");
    assert_eq!(res.rows, vec![vec![Value::Int(1)]]);

    let dry_run = driver
        .explain_query("", "SELECT 1 AS ok", false)
        .await
        .expect("dry_run explain")
        .expect("bigquery explain payload");
    assert_eq!(dry_run.columns[0].name, "bigquery_explain_json");

    driver.close().await.expect("close");
}

#[cfg(feature = "databricks")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_DATABRICKS_HOST, MANTA_TEST_DATABRICKS_HTTP_PATH, MANTA_TEST_DATABRICKS_TOKEN"]
async fn live_databricks_smoke() {
    let workspace_host =
        std::env::var("MANTA_TEST_DATABRICKS_HOST").expect("MANTA_TEST_DATABRICKS_HOST");
    let http_path =
        std::env::var("MANTA_TEST_DATABRICKS_HTTP_PATH").expect("MANTA_TEST_DATABRICKS_HTTP_PATH");
    let token = std::env::var("MANTA_TEST_DATABRICKS_TOKEN").expect("MANTA_TEST_DATABRICKS_TOKEN");

    let mut cfg = ConnectionConfig::new("live-databricks", EngineKind::Databricks, EnvTag::Staging);
    cfg.engine_options = Some(EngineOptions::Databricks {
        workspace_host,
        http_path,
        catalog: std::env::var("MANTA_TEST_DATABRICKS_CATALOG").ok(),
        schema: std::env::var("MANTA_TEST_DATABRICKS_SCHEMA").ok(),
        auth_mode: DatabricksAuthMode::Pat,
        oauth_client_id: None,
        oauth_redirect_port: None,
    });
    let secrets = ResolvedSecrets {
        access_token: Some(token),
        ..Default::default()
    };

    let driver: Arc<dyn DriverAdapter> = registry().connect(cfg, secrets).await.expect("connect");
    assert_eq!(driver.engine(), EngineKind::Databricks);

    let res = driver.execute_read("", "SELECT 1 AS ok", None).await.expect("SELECT 1");
    assert_eq!(res.rows, vec![vec![Value::Int(1)]]);

    driver.close().await.expect("close");
}

#[cfg(feature = "athena")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_ATHENA_REGION and MANTA_TEST_ATHENA_S3_OUTPUT"]
async fn live_athena_smoke() {
    let region = std::env::var("MANTA_TEST_ATHENA_REGION").expect("MANTA_TEST_ATHENA_REGION");
    let s3_output_location =
        std::env::var("MANTA_TEST_ATHENA_S3_OUTPUT").expect("MANTA_TEST_ATHENA_S3_OUTPUT");
    let aws_profile = std::env::var("MANTA_TEST_ATHENA_PROFILE").ok().filter(|s| !s.is_empty());
    let auth_mode = if aws_profile.is_some() {
        AwsAuthMode::Profile
    } else {
        AwsAuthMode::Env
    };

    let mut cfg = ConnectionConfig::new("live-athena", EngineKind::Athena, EnvTag::Staging);
    cfg.engine_options = Some(EngineOptions::Athena {
        region,
        workgroup: std::env::var("MANTA_TEST_ATHENA_WORKGROUP").unwrap_or_else(|_| "primary".into()),
        s3_output_location,
        catalog: std::env::var("MANTA_TEST_ATHENA_CATALOG").ok(),
        auth_mode,
        aws_profile,
    });

    let driver: Arc<dyn DriverAdapter> = registry()
        .connect(cfg, ResolvedSecrets::default())
        .await
        .expect("connect");
    assert_eq!(driver.engine(), EngineKind::Athena);

    let res = driver.execute_read("", "SELECT 1 AS ok", None).await.expect("SELECT 1");
    assert_eq!(res.rows, vec![vec![Value::Int(1)]]);

    driver.close().await.expect("close");
}
