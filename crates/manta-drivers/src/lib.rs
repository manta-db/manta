//! Database drivers, connection store and manager for Manta.

#[cfg(all(feature = "sqlite", feature = "sqlcipher"))]
compile_error!("features `sqlite` and `sqlcipher` are mutually exclusive");

#[cfg(feature = "athena")]
pub mod athena;
#[cfg(feature = "bigquery")]
pub mod bigquery;
#[cfg(any(feature = "postgres", feature = "redshift", feature = "questdb", feature = "mysql", feature = "doris", feature = "starrocks"))]
mod cancel;
#[cfg(feature = "clickhouse")]
pub mod clickhouse;
pub mod cloud_auth;
#[cfg(feature = "databricks")]
pub mod databricks;
#[cfg(feature = "druid")]
pub mod druid;
#[cfg(feature = "duckdb")]
pub mod duckdb;
#[cfg(feature = "http-driver")]
pub mod http;
pub mod manager;
#[cfg(feature = "mongodb")]
pub mod mongodb;
#[cfg(feature = "mssql")]
pub mod mssql;
#[cfg(any(feature = "mysql", feature = "doris", feature = "starrocks"))]
pub mod mysql;
#[cfg(feature = "http-driver")]
pub mod oauth;
#[cfg(feature = "pinot")]
pub mod pinot;
#[cfg(any(feature = "postgres", feature = "redshift", feature = "questdb"))]
pub mod postgres;
pub mod profiles;
#[cfg(feature = "redis")]
pub mod redis;
#[cfg(feature = "snowflake")]
pub mod snowflake;
pub mod sql_util;
#[cfg(any(feature = "sqlite", feature = "sqlcipher"))]
pub mod sqlite;
pub mod ssh;
pub mod store;
pub mod tls;
#[cfg(any(feature = "trino", feature = "presto"))]
pub mod trino_presto;

use std::sync::Arc;

use manta_core::driver::DriverRegistry;

use crate::ssh::SshTunnelManager;

/// Registers every driver whose cargo feature is enabled. Drivers that can tunnel
/// (PostgreSQL, Redshift, QuestDB, MySQL, MariaDB, Doris, StarRocks, ClickHouse, Trino, Presto, Druid, Pinot, MSSQL, Redis, MongoDB)
/// share `ssh`; each driver owns its tunnel for its lifetime. Cloud engines (Snowflake, BigQuery, Databricks, Athena) do not tunnel.
// Without a tunnelling driver `ssh` (and, with no driver at all, `reg`) goes unused.
#[cfg_attr(
    not(any(feature = "postgres", feature = "redshift", feature = "questdb", feature = "mysql", feature = "doris", feature = "starrocks", feature = "clickhouse", feature = "trino", feature = "presto", feature = "druid", feature = "pinot", feature = "snowflake", feature = "bigquery", feature = "databricks", feature = "athena", feature = "mssql", feature = "redis", feature = "mongodb")),
    allow(unused_variables)
)]
pub fn register_builtin_drivers(reg: &mut DriverRegistry, ssh: Arc<SshTunnelManager>) {
    #[cfg(any(feature = "sqlite", feature = "sqlcipher"))]
    {
        let ssh_sqlite = ssh.clone();
        reg.register(
            manta_core::connection::EngineKind::Sqlite,
            Arc::new(move |(cfg, secrets)| {
                let ssh_sqlite = ssh_sqlite.clone();
                Box::pin(async move {
                    let drv = sqlite::SqliteDriver::connect_with_ssh(
                        &cfg,
                        &secrets,
                        Some(ssh_sqlite),
                    )
                    .await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(feature = "duckdb")]
    reg.register(
        manta_core::connection::EngineKind::DuckDb,
        Arc::new(|(cfg, secrets)| {
            Box::pin(async move {
                let drv = duckdb::DuckDbDriver::connect(&cfg, &secrets).await?;
                Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
            })
        }),
    );
    #[cfg(any(feature = "postgres", feature = "redshift", feature = "questdb"))]
    {
        let engines: &[manta_core::connection::EngineKind] = &[
            #[cfg(feature = "postgres")]
            manta_core::connection::EngineKind::Postgres,
            #[cfg(feature = "redshift")]
            manta_core::connection::EngineKind::Redshift,
            #[cfg(feature = "questdb")]
            manta_core::connection::EngineKind::QuestDb,
        ];
        for &engine in engines {
            let ssh = ssh.clone();
            reg.register(
                engine,
                Arc::new(move |(cfg, secrets)| {
                    let ssh = ssh.clone();
                    Box::pin(async move {
                        let drv = postgres::PostgresDriver::connect(&cfg, &secrets, ssh).await?;
                        Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                    })
                }),
            );
        }
    }
    #[cfg(any(feature = "mysql", feature = "doris", feature = "starrocks"))]
    {
        let engines: &[manta_core::connection::EngineKind] = &[
            #[cfg(feature = "mysql")]
            manta_core::connection::EngineKind::MySql,
            #[cfg(feature = "mysql")]
            manta_core::connection::EngineKind::MariaDb,
            #[cfg(feature = "doris")]
            manta_core::connection::EngineKind::Doris,
            #[cfg(feature = "starrocks")]
            manta_core::connection::EngineKind::StarRocks,
        ];
        for &engine in engines {
            let ssh = ssh.clone();
            reg.register(
                engine,
                Arc::new(move |(cfg, secrets)| {
                    let ssh = ssh.clone();
                    Box::pin(async move {
                        let drv = mysql::MySqlDriver::connect(&cfg, &secrets, ssh).await?;
                        Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                    })
                }),
            );
        }
    }
    #[cfg(feature = "clickhouse")]
    {
        let ssh = ssh.clone();
        reg.register(
            manta_core::connection::EngineKind::ClickHouse,
            Arc::new(move |(cfg, secrets)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = clickhouse::ClickHouseDriver::connect(&cfg, &secrets, ssh).await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(any(feature = "trino", feature = "presto"))]
    {
        let engines: &[manta_core::connection::EngineKind] = &[
            #[cfg(feature = "trino")]
            manta_core::connection::EngineKind::Trino,
            #[cfg(feature = "presto")]
            manta_core::connection::EngineKind::Presto,
        ];
        for &engine in engines {
            let ssh = ssh.clone();
            reg.register(
                engine,
                Arc::new(move |(cfg, secrets)| {
                    let ssh = ssh.clone();
                    Box::pin(async move {
                        let drv =
                            trino_presto::TrinoPrestoDriver::connect(&cfg, &secrets, ssh).await?;
                        Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                    })
                }),
            );
        }
    }
    #[cfg(feature = "druid")]
    {
        let ssh = ssh.clone();
        reg.register(
            manta_core::connection::EngineKind::Druid,
            Arc::new(move |(cfg, secrets)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = druid::DruidDriver::connect(&cfg, &secrets, ssh).await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(feature = "pinot")]
    {
        let ssh = ssh.clone();
        reg.register(
            manta_core::connection::EngineKind::Pinot,
            Arc::new(move |(cfg, secrets)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = pinot::PinotDriver::connect(&cfg, &secrets, ssh).await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(feature = "snowflake")]
    {
        let ssh = ssh.clone();
        reg.register_with_context(
            manta_core::connection::EngineKind::Snowflake,
            Arc::new(move |(cfg, secrets, ctx)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = snowflake::SnowflakeDriver::connect(
                        &cfg,
                        &secrets,
                        ssh,
                        ctx.token_persist,
                    )
                    .await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(feature = "bigquery")]
    {
        let ssh = ssh.clone();
        reg.register_with_context(
            manta_core::connection::EngineKind::BigQuery,
            Arc::new(move |(cfg, secrets, ctx)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = bigquery::BigQueryDriver::connect(
                        &cfg,
                        &secrets,
                        ssh,
                        ctx.token_persist,
                    )
                    .await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(feature = "databricks")]
    {
        let ssh = ssh.clone();
        reg.register_with_context(
            manta_core::connection::EngineKind::Databricks,
            Arc::new(move |(cfg, secrets, ctx)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = databricks::DatabricksDriver::connect(
                        &cfg,
                        &secrets,
                        ssh,
                        ctx.token_persist,
                    )
                    .await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(feature = "athena")]
    {
        let ssh = ssh.clone();
        reg.register(
            manta_core::connection::EngineKind::Athena,
            Arc::new(move |(cfg, secrets)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = athena::AthenaDriver::connect(&cfg, &secrets, ssh).await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(feature = "mssql")]
    {
        let ssh = ssh.clone();
        reg.register(
            manta_core::connection::EngineKind::MsSql,
            Arc::new(move |(cfg, secrets)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = mssql::MsSqlDriver::connect(&cfg, &secrets, ssh).await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(feature = "redis")]
    {
        use manta_core::connection::EngineKind;
        for engine in
            [EngineKind::Redis, EngineKind::Valkey, EngineKind::KeyDb, EngineKind::Dragonfly]
        {
            let ssh = ssh.clone();
            reg.register(
                engine,
                Arc::new(move |(cfg, secrets)| {
                    let ssh = ssh.clone();
                    Box::pin(async move {
                        let drv = redis::RedisDriver::connect(&cfg, &secrets, ssh).await?;
                        Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                    })
                }),
            );
        }
    }
    #[cfg(feature = "mongodb")]
    {
        let ssh = ssh.clone();
        reg.register(
            manta_core::connection::EngineKind::MongoDb,
            Arc::new(move |(cfg, secrets)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = mongodb::MongoDbDriver::connect(&cfg, &secrets, ssh).await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
}
