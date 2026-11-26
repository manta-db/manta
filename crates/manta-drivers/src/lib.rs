//! Database drivers, connection store and manager for Manta.

#[cfg(all(feature = "sqlite", feature = "sqlcipher"))]
compile_error!("features `sqlite` and `sqlcipher` are mutually exclusive");

pub mod manager;
pub mod sql_util;
#[cfg(any(feature = "sqlite", feature = "sqlcipher"))]
pub mod sqlite;
pub mod ssh;
pub mod store;
pub mod tls;

use manta_core::driver::DriverRegistry;

/// Registers every driver whose cargo feature is enabled.
#[cfg_attr(
    not(any(feature = "sqlite", feature = "sqlcipher")),
    allow(unused_variables)
)]
pub fn register_builtin_drivers(reg: &mut DriverRegistry) {
    #[cfg(any(feature = "sqlite", feature = "sqlcipher"))]
    reg.register(
        manta_core::connection::EngineKind::Sqlite,
        std::sync::Arc::new(|(cfg, secrets)| {
            Box::pin(async move {
                let drv = sqlite::SqliteDriver::connect(&cfg, &secrets).await?;
                Ok(std::sync::Arc::new(drv)
                    as std::sync::Arc<dyn manta_core::driver::DriverAdapter>)
            })
        }),
    );
}
