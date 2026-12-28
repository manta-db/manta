//! Shared connection cache: one live driver per saved connection id.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use manta_core::connection::{ConnectionConfig, ResolvedSecrets};
use manta_core::driver::{
    ConnectContext, DriverAdapter, DriverProvider, DriverRegistry, TokenPersistFn,
};
use manta_core::engine_spec::ConnectionFormKind;
use manta_core::{MantaError, Result};
use tokio::sync::{Notify, OnceCell};

use crate::profiles::{default_profiles_path, resolve_effective_connection};
use crate::store::ConnectionStore;

/// How often a retired driver checks whether its last user has let go.
const RETIRE_POLL: Duration = Duration::from_millis(200);

#[derive(Default)]
struct SlotInner {
    cell: OnceCell<Arc<dyn DriverAdapter>>,
    /// The saved settings that the driver was opened with.
    settings: OnceLock<ConnectionConfig>,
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

/// Tracks an asynchronous `retire` task so [`ConnectionManager::begin_maintenance`] can wait
/// for retired drivers to close before touching on-disk files.
struct RetiringEntry {
    done: AtomicBool,
    notify: Notify,
}

/// Resolves and caches drivers for saved connections; used by both the UI and the bridge.
pub struct ConnectionManager {
    registry: DriverRegistry,
    store: Arc<ConnectionStore>,
    slots: Mutex<HashMap<String, Slot>>,
    /// Connections currently locked for exclusive maintenance (e.g. SQLite restore).
    maintenance: Arc<Mutex<HashSet<String>>>,
    /// Active background `retire()` tasks per connection ID.
    retiring: Arc<Mutex<HashMap<String, Vec<Arc<RetiringEntry>>>>>,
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
            retiring: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Places `id` in exclusive maintenance mode, disconnects any cached driver, and awaits
    /// completion of any in-flight connect or `retire()` close for `id` so no driver handle
    /// remains open against the target database.
    ///
    /// Returns an error if `id` is already in maintenance mode. Dropping the returned guard
    /// re-enables driver acquisition.
    pub async fn begin_maintenance(&self, id: &str) -> Result<MaintenanceGuard> {
        // Atomically enter maintenance and remove any current slot before releasing locks.
        let removed_slot = {
            let mut set = self.maintenance.lock().unwrap_or_else(|e| e.into_inner());
            if !set.insert(id.to_string()) {
                return Err(MantaError::Connection(
                    "Connection is already busy with a restore operation".into(),
                ));
            }
            self.slots().remove(id)
        };
        let guard = MaintenanceGuard {
            id: id.to_string(),
            maintenance: self.maintenance.clone(),
        };

        // Wait for any in-flight `driver()` using `removed_slot` to finish/drop, then close it.
        if let Some(slot) = removed_slot {
            while Arc::strong_count(&slot) > 1
                || slot.cell.get().is_some_and(|d| Arc::strong_count(d) > 1)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            if let Some(driver) = slot.cell.get() {
                let _ = driver.close().await;
            }
        }

        // Wait for any previously `retire()`d drivers for `id` to finish closing.
        let pending: Vec<Arc<RetiringEntry>> = {
            let map = self.retiring.lock().unwrap_or_else(|e| e.into_inner());
            map.get(id).cloned().unwrap_or_default()
        };
        for entry in pending {
            while !entry.done.load(Ordering::Acquire) {
                let notified = entry.notify.notified();
                if entry.done.load(Ordering::Acquire) {
                    break;
                }
                notified.await;
            }
        }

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
        if cfg.engine.spec().form_kind == ConnectionFormKind::File
            && let Some(path) = &cfg.file_path
            && path.as_os_str() != ":memory:"
            && !path.exists()
            && path
                .parent()
                .is_none_or(|dir| dir.as_os_str().is_empty() || dir.is_dir())
        {
            return Ok(TestOutcome::FileMissing);
        }
        let (cfg, secrets) = tokio::task::spawn_blocking(move || {
            let profiles_path = default_profiles_path();
            resolve_effective_connection(cfg, secrets, profiles_path.as_deref())
        })
        .await
        .map_err(|e| MantaError::Connection(format!("profile resolution failed: {e}")))??;
        let started = Instant::now();
        let driver = tokio::time::timeout(
            TEST_TIMEOUT,
            self.registry
                .connect_with_context(cfg, secrets, ConnectContext::default()),
        )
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

    /// The driver for `id`, and the saved settings that it was opened with. The store has others
    /// if something changed them and did not retire the driver.
    pub async fn driver_and_settings(
        &self,
        id: &str,
    ) -> Result<(Arc<dyn DriverAdapter>, ConnectionConfig)> {
        let slot = self.slot(id)?;
        let driver = self.open(id, &slot).await?;
        let settings = slot.settings.get().expect("an open driver has settings");
        Ok((driver, settings.clone()))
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
        let entry = Arc::new(RetiringEntry {
            done: AtomicBool::new(false),
            notify: Notify::new(),
        });
        {
            let mut map = self.retiring.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(id.to_string()).or_default().push(entry.clone());
        }
        let retiring = self.retiring.clone();
        let conn_id = id.to_string();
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
            entry.done.store(true, Ordering::Release);
            entry.notify.notify_waiters();
            let mut map = retiring.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(list) = map.get_mut(&conn_id) {
                list.retain(|e| !Arc::ptr_eq(e, &entry));
                if list.is_empty() {
                    map.remove(&conn_id);
                }
            }
        });
    }
}

#[async_trait]
impl DriverProvider for ConnectionManager {
    fn is_connected(&self, connection_id: &str) -> bool {
        ConnectionManager::is_connected(self, connection_id)
    }

    async fn driver(&self, connection_id: &str) -> Result<Arc<dyn DriverAdapter>> {
        let slot = self.slot(connection_id)?;
        self.open(connection_id, &slot).await
    }
}

impl ConnectionManager {
    fn slot(&self, connection_id: &str) -> Result<Slot> {
        let maint = self.maintenance.lock().unwrap_or_else(|e| e.into_inner());
        if maint.contains(connection_id) {
            return Err(MantaError::Connection(
                "Connection is temporarily unavailable during restore".into(),
            ));
        }
        Ok(self
            .slots()
            .entry(connection_id.to_string())
            .or_default()
            .clone())
    }

    /// The driver of `slot`, which is opened if it is not yet.
    async fn open(&self, connection_id: &str, slot: &Slot) -> Result<Arc<dyn DriverAdapter>> {
        let init = slot
            .cell
            .get_or_try_init(|| async {
                let store = self.store.clone();
                let id = connection_id.to_string();
                // The store may hit the OS keyring, which blocks.
                let (saved, (cfg, secrets)) = tokio::task::spawn_blocking(move || {
                    let cfg = store.get(&id)?.ok_or_else(|| {
                        MantaError::Connection(format!("unknown connection: {id}"))
                    })?;
                    let secrets = store.resolve_secrets(&id)?;
                    let profiles_path = default_profiles_path();
                    let saved = cfg.clone();
                    resolve_effective_connection(cfg, secrets, profiles_path.as_deref())
                        .map(|effective| (saved, effective))
                })
                .await
                .map_err(|e| MantaError::Connection(format!("config load failed: {e}")))??;
                // Re-check maintenance before opening the database file / network socket.
                if self
                    .maintenance
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(connection_id)
                {
                    return Err(MantaError::Connection(
                        "Connection is temporarily unavailable during restore".into(),
                    ));
                }
                let persist_store = Arc::clone(&self.store);
                let persist_id = connection_id.to_string();
                let token_persist: TokenPersistFn = Arc::new(move |tokens| {
                    persist_store.update_oauth_tokens(&persist_id, tokens)
                });
                let ctx = ConnectContext {
                    token_persist: Some(token_persist),
                };
                let driver = self.registry.connect_with_context(cfg, secrets, ctx).await?;
                // A try that failed left none, and only one try can end well.
                let _ = slot.settings.set(saved);
                Ok(driver)
            })
            .await;
        match init {
            Ok(driver) => {
                let driver = driver.clone();
                let (current, retired) = {
                    let slots = self.slots();
                    let current = slots
                        .get(connection_id)
                        .is_some_and(|s| Arc::ptr_eq(s, slot));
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
                    Arc::ptr_eq(s, slot) && !s.cell.initialized() && Arc::strong_count(s) == 2
                }) {
                    slots.remove(connection_id);
                }
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use manta_core::connection::{EngineKind, EngineOptions, EnvTag, SnowflakeAuthMode};
    use manta_core::driver::{
        CellEdit, ConnectContext, DriverCapabilities, OAuthTokenSet, PageRequest, QueryResult,
        SchemaSummary,
    };

    use super::*;
    use crate::store::InMemorySecretStore;

    struct DummyDriver;

    #[async_trait]
    impl DriverAdapter for DummyDriver {
        fn engine(&self) -> EngineKind {
            EngineKind::Postgres
        }
        fn capabilities(&self) -> DriverCapabilities {
            DriverCapabilities::default()
        }
        async fn list_databases(&self) -> Result<Vec<String>> {
            Ok(vec![])
        }
        async fn get_schema(&self, _: &str, _: Option<&str>) -> Result<SchemaSummary> {
            Ok(SchemaSummary::default())
        }
        async fn fetch_page(&self, _: &str, _: PageRequest) -> Result<QueryResult> {
            Ok(QueryResult::default())
        }
        async fn execute_read(&self, _: &str, _: &str, _: Option<usize>) -> Result<QueryResult> {
            Ok(QueryResult::default())
        }
        async fn execute_write(&self, _: &str, _: &str) -> Result<QueryResult> {
            Ok(QueryResult::default())
        }
        async fn apply_edits(&self, _: &str, _: &str, _: &[CellEdit]) -> Result<u64> {
            Ok(0)
        }
        async fn close(&self) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn connection_manager_driver_wires_token_persist_and_test_passes_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(ConnectionStore::new(
            dir.path().join("connections.json"),
            Arc::new(InMemorySecretStore::default()),
        ));

        let mut cfg = ConnectionConfig::new("snow", EngineKind::Postgres, EnvTag::Prod);
        cfg.engine_options = Some(EngineOptions::Snowflake {
            account: "xy123".into(),
            warehouse: None,
            role: None,
            schema: None,
            auth_mode: SnowflakeAuthMode::OAuthPkce,
            oauth_client_id: Some("cid".into()),
            oauth_redirect_port: None,
            oauth_scope: None,
        });
        let saved = store
            .save(
                cfg,
                ResolvedSecrets {
                    client_secret: Some("keep-secret".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let saw_persist = Arc::new(Mutex::new(Vec::<bool>::new()));
        let saw_flag = saw_persist.clone();
        let mut reg = DriverRegistry::new();
        reg.register_with_context(
            EngineKind::Postgres,
            Arc::new(move |(_cfg, _secrets, ctx): (_, _, ConnectContext)| {
                let saw_flag = saw_flag.clone();
                Box::pin(async move {
                    saw_flag
                        .lock()
                        .unwrap()
                        .push(ctx.token_persist.is_some());
                    if let Some(persist) = ctx.token_persist {
                        persist(OAuthTokenSet {
                            access_token: "fresh-access".into(),
                            refresh_token: Some("fresh-refresh".into()),
                            expires_at: 1_900_000_000,
                        })?;
                    }
                    Ok(Arc::new(DummyDriver) as Arc<dyn DriverAdapter>)
                })
            }),
        );

        let mgr = ConnectionManager::new(reg, store.clone());

        // `test` must pass `token_persist: None`.
        mgr.test(saved.clone(), ResolvedSecrets::default())
            .await
            .unwrap();
        assert_eq!(*saw_persist.lock().unwrap(), vec![false]);

        // `driver` must pass `token_persist: Some(...)` wired to `store.update_oauth_tokens`.
        mgr.driver(&saved.id).await.unwrap();
        assert_eq!(*saw_persist.lock().unwrap(), vec![false, true]);

        let updated = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(updated.client_secret.as_deref(), Some("keep-secret"));
        assert_eq!(updated.oauth_access_token.as_deref(), Some("fresh-access"));
        assert_eq!(
            updated.oauth_refresh_token.as_deref(),
            Some("fresh-refresh")
        );
        assert_eq!(updated.oauth_expires_at, Some(1_900_000_000));
    }
}
