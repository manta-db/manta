//! Shared connection cache: one live driver per saved connection id.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use manta_core::driver::{DriverAdapter, DriverProvider, DriverRegistry};
use manta_core::{MantaError, Result};
use tokio::sync::OnceCell;

use crate::store::ConnectionStore;

type Slot = Arc<OnceCell<Arc<dyn DriverAdapter>>>;

/// Resolves and caches drivers for saved connections; used by both the UI and the bridge.
pub struct ConnectionManager {
    registry: DriverRegistry,
    store: Arc<ConnectionStore>,
    slots: Mutex<HashMap<String, Slot>>,
}

impl ConnectionManager {
    pub fn new(registry: DriverRegistry, store: Arc<ConnectionStore>) -> Self {
        Self {
            registry,
            store,
            slots: Mutex::new(HashMap::new()),
        }
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// True when a driver for `id` is connected and cached.
    pub fn is_connected(&self, id: &str) -> bool {
        self.slots().get(id).is_some_and(|s| s.initialized())
    }

    /// Drops the cached driver for `id` (if any) and closes it.
    pub async fn disconnect(&self, id: &str) -> Result<()> {
        let slot = self.slots().remove(id);
        match slot.and_then(|s| s.get().cloned()) {
            Some(driver) => driver.close().await,
            None => Ok(()),
        }
    }
}

#[async_trait]
impl DriverProvider for ConnectionManager {
    async fn driver(&self, connection_id: &str) -> Result<Arc<dyn DriverAdapter>> {
        let slot = self
            .slots()
            .entry(connection_id.to_string())
            .or_default()
            .clone();
        let init = slot
            .get_or_try_init(|| async {
                let store = self.store.clone();
                let id = connection_id.to_string();
                // The store may hit the OS keyring, which blocks.
                let (cfg, secrets) = tokio::task::spawn_blocking(move || {
                    let cfg = store.get(&id)?.ok_or_else(|| {
                        MantaError::Connection(format!("unknown connection: {id}"))
                    })?;
                    let secrets = store.resolve_secrets(&id)?;
                    Ok::<_, MantaError>((cfg, secrets))
                })
                .await
                .map_err(|e| MantaError::Connection(format!("config load failed: {e}")))??;
                self.registry.connect(cfg, secrets).await
            })
            .await;
        match init {
            Ok(driver) => {
                let driver = driver.clone();
                let current = self
                    .slots()
                    .get(connection_id)
                    .is_some_and(|s| Arc::ptr_eq(s, &slot));
                if current {
                    return Ok(driver);
                }
                // `disconnect` ran while we were connecting: don't leak the new driver.
                let _ = driver.close().await;
                Err(MantaError::Connection(format!(
                    "connection {connection_id} was disconnected while connecting"
                )))
            }
            Err(e) => {
                // Drop the empty slot only when nobody else is waiting on it
                // (map + this call = 2 refs); a waiter may be retrying the init.
                let mut slots = self.slots();
                if slots.get(connection_id).is_some_and(|s| {
                    Arc::ptr_eq(s, &slot) && !s.initialized() && Arc::strong_count(s) == 2
                }) {
                    slots.remove(connection_id);
                }
                Err(e)
            }
        }
    }
}
