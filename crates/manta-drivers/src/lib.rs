//! Database drivers, connection store and manager for Manta.

#[cfg(all(feature = "sqlite", feature = "sqlcipher"))]
compile_error!("features `sqlite` and `sqlcipher` are mutually exclusive");

#[cfg(any(feature = "postgres", feature = "mysql"))]
mod cancel;
#[cfg(feature = "duckdb")]
pub mod duckdb;
pub mod manager;
#[cfg(feature = "mysql")]
pub mod mysql;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod sql_util;
#[cfg(any(feature = "sqlite", feature = "sqlcipher"))]
pub mod sqlite;
pub mod ssh;
pub mod store;
pub mod tls;

use std::sync::Arc;

use manta_core::driver::DriverRegistry;

use crate::ssh::SshTunnelManager;

/// Registers every driver whose cargo feature is enabled. Drivers that can tunnel
/// (PostgreSQL, MySQL, MariaDB) share `ssh`; each driver owns its tunnel for its lifetime.
// Without a tunnelling driver `ssh` (and, with no driver at all, `reg`) goes unused.
#[cfg_attr(
    not(any(feature = "postgres", feature = "mysql")),
    allow(unused_variables)
)]
pub fn register_builtin_drivers(reg: &mut DriverRegistry, ssh: Arc<SshTunnelManager>) {
    #[cfg(any(feature = "sqlite", feature = "sqlcipher"))]
    reg.register(
        manta_core::connection::EngineKind::Sqlite,
        Arc::new(|(cfg, secrets)| {
            Box::pin(async move {
                let drv = sqlite::SqliteDriver::connect(&cfg, &secrets).await?;
                Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
            })
        }),
    );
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
    #[cfg(feature = "postgres")]
    {
        let ssh = ssh.clone();
        reg.register(
            manta_core::connection::EngineKind::Postgres,
            Arc::new(move |(cfg, secrets)| {
                let ssh = ssh.clone();
                Box::pin(async move {
                    let drv = postgres::PostgresDriver::connect(&cfg, &secrets, ssh).await?;
                    Ok(Arc::new(drv) as Arc<dyn manta_core::driver::DriverAdapter>)
                })
            }),
        );
    }
    #[cfg(feature = "mysql")]
    for engine in [
        manta_core::connection::EngineKind::MySql,
        manta_core::connection::EngineKind::MariaDb,
    ] {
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
