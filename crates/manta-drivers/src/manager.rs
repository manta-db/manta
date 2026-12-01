//! Shared connection cache: one live driver per saved connection id.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::driver::{DriverAdapter, DriverProvider, DriverRegistry};
use manta_core::{MantaError, Result};
use tokio::sync::OnceCell;

use crate::store::ConnectionStore;

/// How often a retired driver checks whether its last user has let go.
const RETIRE_POLL: Duration = Duration::from_millis(200);

#[derive(Default)]
struct SlotInner {
    cell: OnceCell<Arc<dyn DriverAdapter>>,
    /// Set (under the slots lock) by `retire`, whose task then owns closing the driver.
    retired: AtomicBool,
}

type Slot = Arc<SlotInner>;

/// How long [`ConnectionManager::test`] waits for a connection: past the drivers' own 15 s
/// connect timeouts (SSH, Postgres), so their more precise errors show first.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(20);

/// How a connection test ended without an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestOutcome {
    /// Connected (and closed again) in this many whole milliseconds.
    Connected { elapsed_ms: u64 },
    /// The database file does not exist yet; connecting would create it.
    FileMissing,
}

/// Resolves and caches drivers for saved connections; used by both the UI and the bridge.
pub struct ConnectionManager {
    registry: DriverRegistry,
    store: Arc<ConnectionStore>,
    slots: Mutex<HashMap<String, Slot>>,
    /// Connections currently locked for exclusive maintenance (e.g. SQLite restore).
    maintenance: Arc<Mutex<HashSet<String>>>,
}

/// RAII guard holding exclusive maintenance mode on a connection ID.
///
/// While alive, [`DriverProvider::driver`] rejects requests for this connection so no tab,
/// schema reload, or MCP session can reopen the database file mid-restore.
pub struct MaintenanceGuard {
    id: String,
    maintenance: Arc<Mutex<HashSet<String>>>,
}

impl Drop for MaintenanceGuard {
    fn drop(&mut self) {
        let mut set = self.maintenance.lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.id);
    }
}

impl ConnectionManager {
    pub fn new(registry: DriverRegistry, store: Arc<ConnectionStore>) -> Self {
        Self {
            registry,
            store,
            slots: Mutex::new(HashMap::new()),
            maintenance: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Places `id` in exclusive maintenance mode and disconnects any cached driver.
    ///
    /// Returns an error if `id` is already in maintenance mode. Dropping the returned guard
    /// re-enables driver acquisition.
    pub async fn begin_maintenance(&self, id: &str) -> Result<MaintenanceGuard> {
        {
            let mut set = self.maintenance.lock().unwrap_or_else(|e| e.into_inner());
            if !set.insert(id.to_string()) {
                return Err(MantaError::Connection(
                    "Connection is already busy with a restore operation".into(),
                ));
            }
        }
        let guard = MaintenanceGuard {
            id: id.to_string(),
            maintenance: self.maintenance.clone(),
        };
        let _ = self.disconnect(id).await;
        Ok(guard)
    }

    /// Connects with `cfg` and `secrets` (an unsaved or edited config), then closes the
    /// driver again. Never touches the cache. A file database whose file is missing (in a
    /// directory that exists) is reported without connecting, since opening would create it.
    pub async fn test(
        &self,
        cfg: ConnectionConfig,
        secrets: ResolvedSecrets,
    ) -> Result<TestOutcome> {
        if matches!(cfg.engine, EngineKind::Sqlite | EngineKind::DuckDb)
            && let Some(path) = &cfg.file_path
            && path.as_os_str() != ":memory:"
            && !path.exists()
            && path
                .parent()
                .is_none_or(|dir| dir.as_os_str().is_empty() || dir.is_dir())
        {
            return Ok(TestOutcome::FileMissing);
        }
        let started = Instant::now();
        let driver = tokio::time::timeout(TEST_TIMEOUT, self.registry.connect(cfg, secrets))
            .await
            .map_err(|_| {
                MantaError::Connection(format!("timed out after {} s", TEST_TIMEOUT.as_secs()))
            })??;
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let _ = driver.close().await;
        Ok(TestOutcome::Connected { elapsed_ms })
    }

    /// True when a driver for `id` is connected and cached.
    pub fn is_connected(&self, id: &str) -> bool {
        self.slots().get(id).is_some_and(|s| s.cell.initialized())
    }

    /// Drops the cached driver for `id` (if any) and closes it.
    pub async fn disconnect(&self, id: &str) -> Result<()> {
        let slot = self.slots().remove(id);
        match slot.and_then(|s| s.cell.get().cloned()) {
            Some(driver) => driver.close().await,
            None => Ok(()),
        }
    }

    /// Drops the cached driver for `id` so the next `driver(id)` connects afresh, without
    /// interrupting work already using the old one: it is closed once nobody else holds it.
    /// Returns immediately; must be called inside a tokio runtime (it spawns the close task).
    pub fn retire(&self, id: &str) {
        let slot = {
            let mut slots = self.slots();
            let Some(slot) = slots.remove(id) else {
                return;
            };
            slot.retired.store(true, Ordering::Relaxed);
            slot
        };
        tokio::spawn(async move {
            // Busy while a `driver()` call is still in flight on this slot or a caller holds
            // the driver.
            while Arc::strong_count(&slot) > 1
                || slot.cell.get().is_some_and(|d| Arc::strong_count(d) > 1)
            {
                tokio::time::sleep(RETIRE_POLL).await;
            }
            if let Some(driver) = slot.cell.get() {
                let _ = driver.close().await;
            }
        });
    }
}

#[async_trait]
impl DriverProvider for ConnectionManager {
    async fn driver(&self, connection_id: &str) -> Result<Arc<dyn DriverAdapter>> {
        let slot = {
            let maint = self.maintenance.lock().unwrap_or_else(|e| e.into_inner());
            if maint.contains(connection_id) {
                return Err(MantaError::Connection(
                    "Connection is temporarily unavailable during restore".into(),
                ));
            }
            self.slots()
                .entry(connection_id.to_string())
                .or_default()
                .clone()
        };
        let init = slot
            .cell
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
                let (current, retired) = {
                    let slots = self.slots();
                    let current = slots
                        .get(connection_id)
                        .is_some_and(|s| Arc::ptr_eq(s, &slot));
                    (current, slot.retired.load(Ordering::Relaxed))
                };
                // After `retire`, this call predates it: use the old driver; the retire task
                // closes it once we are done.
                if current || retired {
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
                    Arc::ptr_eq(s, &slot) && !s.cell.initialized() && Arc::strong_count(s) == 2
                }) {
                    slots.remove(connection_id);
                }
                Err(e)
            }
        }
    }
}
