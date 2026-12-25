use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, DriverAdapter, DriverFactory, DriverProvider, DriverRegistry, PageRequest,
    SortDirection, SortSpec, Value,
};
use manta_drivers::manager::{ConnectionManager, TestOutcome};
use manta_drivers::register_builtin_drivers;
use manta_drivers::sql_util::quote_ident;
use manta_drivers::sqlite::SqliteDriver;
use manta_drivers::store::{ConnectionStore, InMemorySecretStore, SecretStore};

fn sqlite_cfg(id: &str, path: PathBuf) -> ConnectionConfig {
    let mut cfg = ConnectionConfig::new(id, EngineKind::Sqlite, EnvTag::Local);
    cfg.id = id.to_string();
    cfg.file_path = Some(path);
    cfg
}

async fn open(dir: &tempfile::TempDir) -> SqliteDriver {
    let cfg = sqlite_cfg("t", dir.path().join("t.db"));
    let drv = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();
    drv.execute_write(
        "main",
        "CREATE TABLE teams(id INTEGER PRIMARY KEY, title TEXT);
         CREATE TABLE users(id INTEGER PRIMARY KEY, name TEXT NOT NULL, age INTEGER DEFAULT 7,
                            team_id INTEGER REFERENCES teams(id));
         CREATE UNIQUE INDEX users_name ON users(name);
         CREATE VIEW v_users AS SELECT id, name FROM users;
         INSERT INTO teams VALUES (1, 'core');
         INSERT INTO users VALUES (1,'ann',30,1),(2,'bob',25,1),(3,'cy',41,NULL),(4,'di',19,NULL);",
    )
    .await
    .unwrap();
    drv
}

async fn names(drv: &SqliteDriver) -> Vec<Value> {
    let r = drv
        .execute_read("main", "SELECT name FROM users ORDER BY id", None)
        .await
        .unwrap();
    r.rows.into_iter().map(|mut row| row.remove(0)).collect()
}

#[test]
fn sql_util_quotes() {
    assert_eq!(quote_ident(EngineKind::Sqlite, "a\"b"), "\"a\"\"b\"");
    assert_eq!(quote_ident(EngineKind::Postgres, "a\"b"), "\"a\"\"b\"");
    assert_eq!(quote_ident(EngineKind::MySql, "a`b"), "`a``b`");
    assert_eq!(quote_ident(EngineKind::MariaDb, "a`b"), "`a``b`");
}

#[test]
fn store_never_writes_plaintext_secret() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub").join("connections.json");
    let mem = Arc::new(InMemorySecretStore::default());
    let store = ConnectionStore::new(path.clone(), mem.clone());

    let mut cfg = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Prod);
    cfg.host = Some("db.example".into());
    let secrets = ResolvedSecrets {
        password: Some("hunter2-plaintext".into()),
        ssh_passphrase: Some("pass-phrase-xyz".into()),
        ..Default::default()
    };
    let saved = store.save(cfg.clone(), secrets).unwrap();
    let secret_ref = saved.secret_ref.clone().expect("secret_ref generated");

    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("hunter2-plaintext"));
    assert!(!raw.contains("pass-phrase-xyz"));
    assert!(raw.contains("db.example"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    // No temp file left behind.
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );

    // Secrets live in the secret store and round-trip.
    assert!(mem.get(&secret_ref).unwrap().is_some());
    let resolved = store.resolve_secrets(&cfg.id).unwrap();
    assert_eq!(resolved.password.as_deref(), Some("hunter2-plaintext"));
    assert_eq!(resolved.ssh_passphrase.as_deref(), Some("pass-phrase-xyz"));
    assert_eq!(
        store.get(&cfg.id).unwrap().unwrap().host.as_deref(),
        Some("db.example")
    );
    assert_eq!(store.list().unwrap().len(), 1);

    store.delete(&cfg.id).unwrap();
    assert!(store.list().unwrap().is_empty());
    assert!(mem.get(&secret_ref).unwrap().is_none());
}

/// Secret store whose `delete` fails, like a locked keyring.
#[derive(Default)]
struct LockedOnDelete(InMemorySecretStore);

impl SecretStore for LockedOnDelete {
    fn get(&self, key: &str) -> manta_core::Result<Option<String>> {
        self.0.get(key)
    }

    fn set(&self, key: &str, value: &str) -> manta_core::Result<()> {
        self.0.set(key, value)
    }

    fn delete(&self, _key: &str) -> manta_core::Result<()> {
        Err(manta_core::MantaError::Auth("keyring locked".into()))
    }
}

/// A keyring failure changes nothing: the connection stays listed with its secret, so the
/// row the UI keeps is true and a retry can still remove both.
#[test]
fn store_delete_keeps_connection_when_secret_delete_fails() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(LockedOnDelete::default());
    let store = ConnectionStore::new(dir.path().join("connections.json"), secrets.clone());
    let cfg = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Local);
    let saved = store
        .save(
            cfg.clone(),
            ResolvedSecrets {
                password: Some("pw".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let secret_ref = saved.secret_ref.expect("secret_ref generated");

    let err = store.delete(&cfg.id).unwrap_err();
    assert!(err.to_string().contains("keyring locked"), "{err}");
    assert_eq!(store.list().unwrap().len(), 1);
    assert!(store.get(&cfg.id).unwrap().is_some());
    assert!(secrets.get(&secret_ref).unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manager_opens_each_connection_once_under_concurrency() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(ConnectionStore::new(
        dir.path().join("connections.json"),
        Arc::new(InMemorySecretStore::default()),
    ));
    store
        .save(
            sqlite_cfg("c1", dir.path().join("c1.db")),
            ResolvedSecrets::default(),
        )
        .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let factory: DriverFactory = Arc::new(move |(cfg, secrets)| {
        let counter = counter.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(50)).await;
            let drv = SqliteDriver::connect(&cfg, &secrets).await?;
            Ok(Arc::new(drv) as Arc<dyn DriverAdapter>)
        })
    });
    let mut reg = DriverRegistry::new();
    reg.register(EngineKind::Sqlite, factory);
    let mgr = Arc::new(ConnectionManager::new(reg, store));

    let mut handles = Vec::new();
    for _ in 0..10 {
        let m = mgr.clone();
        handles.push(tokio::spawn(
            async move { m.driver("c1").await.map(|_| ()) },
        ));
    }
    for h in handles {
        h.await.unwrap().unwrap();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(mgr.is_connected("c1"));

    mgr.disconnect("c1").await.unwrap();
    assert!(!mgr.is_connected("c1"));
    mgr.driver("c1").await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    assert!(mgr.driver("missing").await.is_err());
}

#[tokio::test]
async fn manager_failed_connect_does_not_poison_slot() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(ConnectionStore::new(
        dir.path().join("connections.json"),
        Arc::new(InMemorySecretStore::default()),
    ));
    store
        .save(
            sqlite_cfg("c1", dir.path().join("c1.db")),
            ResolvedSecrets::default(),
        )
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let factory: DriverFactory = Arc::new(move |(cfg, secrets)| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if n == 0 {
                return Err(manta_core::MantaError::Connection("boom".into()));
            }
            let drv = SqliteDriver::connect(&cfg, &secrets).await?;
            Ok(Arc::new(drv) as Arc<dyn DriverAdapter>)
        })
    });
    let mut reg = DriverRegistry::new();
    reg.register(EngineKind::Sqlite, factory);
    let mgr = ConnectionManager::new(reg, store);
    assert!(mgr.driver("c1").await.is_err());
    assert!(!mgr.is_connected("c1"));
    mgr.driver("c1").await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

fn test_ssh() -> std::sync::Arc<manta_drivers::ssh::SshTunnelManager> {
    std::sync::Arc::new(manta_drivers::ssh::SshTunnelManager::new(
        vec![],
        std::env::temp_dir().join("manta-test-known-hosts"),
    ))
}

#[tokio::test]
async fn builtin_registry_supports_sqlite() {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, test_ssh());
    assert!(reg.supports(EngineKind::Sqlite));
}

#[tokio::test]
async fn sqlite_crud_schema_paging() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir).await;

    assert!(
        drv.list_databases()
            .await
            .unwrap()
            .contains(&"main".to_string())
    );

    let summary = drv.get_schema("main", None).await.unwrap();
    let kinds: Vec<_> = summary
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o.kind.as_str()))
        .collect();
    assert_eq!(
        kinds,
        vec![("teams", "table"), ("users", "table"), ("v_users", "view")]
    );

    let users = drv
        .get_schema("main", Some("users"))
        .await
        .unwrap()
        .objects
        .remove(0);
    let id = &users.columns[0];
    assert!(id.is_primary_key && id.name == "id");
    let name = &users.columns[1];
    assert!(!name.nullable && !name.is_primary_key);
    assert_eq!(users.columns[2].default_value.as_deref(), Some("7"));
    assert!(
        users
            .indexes
            .iter()
            .any(|i| i.name == "users_name" && i.is_unique && i.columns == ["name"])
    );
    assert_eq!(users.foreign_keys.len(), 1);
    assert_eq!(users.foreign_keys[0].columns, ["team_id"]);
    assert_eq!(users.foreign_keys[0].referenced_table, "teams");
    assert_eq!(users.foreign_keys[0].referenced_columns, ["id"]);
    assert!(drv.get_schema("main", Some("nope")).await.is_err());

    let page = drv
        .fetch_page(
            "main",
            PageRequest {
                object: "users".into(),
                limit: 2,
                offset: 1,
                sort: vec![SortSpec {
                    column: "age".into(),
                    direction: SortDirection::Desc,
                }],
                filter: Some("age > 20".into()),
                include_row_id: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // age > 20: cy(41), ann(30), bob(25); desc, offset 1 -> ann, bob
    assert_eq!(page.total_count, Some(3));
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.rows[0][1], Value::Text("ann".into()));
    assert_eq!(page.rows[1][1], Value::Text("bob".into()));
    assert_eq!(page.columns[1].name, "name");

    // Writes + limited reads.
    let w = drv
        .execute_write("main", "INSERT INTO users(name, age) VALUES ('ed', 5)")
        .await
        .unwrap();
    assert_eq!(w.rows_affected, 1);
    let r = drv
        .execute_read("main", "SELECT id FROM users ORDER BY id", Some(3))
        .await
        .unwrap();
    assert_eq!(r.rows.len(), 3);
    assert!(r.truncated);

    // Edit by primary key, with a value that must be bound, not interpolated.
    let n = drv
        .apply_edits(
            "main",
            "users",
            &[CellEdit {
                primary_key: vec![("id".into(), Value::Int(1))],
                column: "name".into(),
                new_value: Value::Text("o'brien\"; DROP TABLE users; --".into()),
                extra_sets: vec![],
                limit_one: false,
                unset_columns: Vec::new(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(
        names(&drv).await[0],
        Value::Text("o'brien\"; DROP TABLE users; --".into())
    );
}

#[tokio::test]
async fn sqlite_read_layer_blocks_writes_directly() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir).await;
    assert!(
        drv.execute_read("main", "DELETE FROM users", None)
            .await
            .is_err()
    );
    assert_eq!(names(&drv).await.len(), 4);
    assert!(
        drv.execute_read("main", "SELECT load_extension('x')", None)
            .await
            .is_err()
    );
    // Persistent connection state must not be reachable from the read path.
    let att = dir.path().join("att.db");
    let attach = format!("ATTACH '{}' AS a", att.display());
    assert!(drv.execute_read("main", &attach, None).await.is_err());
    assert!(!att.exists());
    assert!(
        drv.execute_read("main", "PRAGMA journal_mode=OFF", None)
            .await
            .is_err()
    );
    assert!(
        drv.execute_read("main", "PRAGMA foreign_keys=ON", None)
            .await
            .is_err()
    );
    let mode = drv
        .execute_read("main", "PRAGMA journal_mode", None)
        .await
        .unwrap();
    assert_eq!(mode.rows[0][0], Value::Text("delete".into()));
    let info = drv
        .execute_read("main", "PRAGMA table_info(users)", None)
        .await
        .unwrap();
    assert_eq!(info.rows.len(), 4);
    let out = dir.path().join("out.db");
    let vacuum = format!("VACUUM INTO '{}'", out.display());
    assert!(drv.execute_read("main", &vacuum, None).await.is_err());
    assert!(!out.exists());
    assert!(drv.execute_read("main", "BEGIN", None).await.is_err());
    // query_only was reset: writes work again.
    drv.execute_write("main", "DELETE FROM users WHERE id = 4")
        .await
        .unwrap();
    assert_eq!(names(&drv).await.len(), 3);
}

#[tokio::test]
async fn sqlite_execute_write_rolls_back_failed_batch() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir).await;
    let before = names(&drv).await;
    let res = drv
        .execute_write(
            "main",
            "BEGIN; UPDATE users SET name='x' WHERE id IN (2,3,4); INSERT INTO missing VALUES(1); COMMIT;",
        )
        .await;
    assert!(res.is_err());
    assert_eq!(names(&drv).await, before);
    // No dangling transaction: a new BEGIN would fail if one were still open.
    drv.execute_write(
        "main",
        "BEGIN; UPDATE users SET name='z' WHERE id = 2; COMMIT;",
    )
    .await
    .unwrap();
    assert_eq!(names(&drv).await[1], Value::Text("z".into()));
}

#[tokio::test]
async fn apply_edits_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir).await;
    let before = names(&drv).await;
    let edit = |id: i64, col: &str, v: &str| CellEdit {
        primary_key: vec![("id".into(), Value::Int(id))],
        column: col.into(),
        new_value: Value::Text(v.into()),
        extra_sets: vec![],
        limit_one: false,
        unset_columns: Vec::new(),
    };
    let res = drv
        .apply_edits(
            "main",
            "users",
            &[edit(1, "name", "first"), edit(2, "no_such_col", "x")],
        )
        .await;
    assert!(res.is_err());
    assert_eq!(names(&drv).await, before);

    let empty_pk = CellEdit {
        primary_key: vec![],
        column: "name".into(),
        new_value: Value::Null,
        extra_sets: vec![],
        limit_one: false,
        unset_columns: Vec::new(),
    };
    assert!(drv.apply_edits("main", "users", &[empty_pk]).await.is_err());
    assert_eq!(names(&drv).await, before);
}

#[tokio::test]
async fn sqlite_execute_write_rejects_and_rolls_back_open_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir).await;
    let before = names(&drv).await;
    let res = drv
        .execute_write("main", "BEGIN; UPDATE users SET name='x' WHERE id = 2;")
        .await;
    assert!(matches!(res, Err(manta_core::MantaError::QueryRejected(_))));
    assert_eq!(names(&drv).await, before);
    let edit = CellEdit {
        primary_key: vec![("id".into(), Value::Int(1))],
        column: "name".into(),
        new_value: Value::Text("ok".into()),
        extra_sets: vec![],
        limit_one: false,
        unset_columns: Vec::new(),
    };
    assert_eq!(drv.apply_edits("main", "users", &[edit]).await.unwrap(), 1);
    drv.execute_write("main", "UPDATE users SET name='w' WHERE id = 3")
        .await
        .unwrap();
}

fn registry_with(factory: DriverFactory) -> DriverRegistry {
    let mut reg = DriverRegistry::new();
    reg.register(EngineKind::Sqlite, factory);
    reg
}

fn one_conn_store(dir: &tempfile::TempDir) -> Arc<ConnectionStore> {
    let store = Arc::new(ConnectionStore::new(
        dir.path().join("connections.json"),
        Arc::new(InMemorySecretStore::default()),
    ));
    store
        .save(
            sqlite_cfg("c1", dir.path().join("c1.db")),
            ResolvedSecrets::default(),
        )
        .unwrap();
    store
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manager_failure_with_waiting_caller_keeps_single_tracked_driver() {
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let factory: DriverFactory = Arc::new(move |(cfg, secrets)| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if n == 0 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                return Err(manta_core::MantaError::Connection("boom".into()));
            }
            let drv = SqliteDriver::connect(&cfg, &secrets).await?;
            Ok(Arc::new(drv) as Arc<dyn DriverAdapter>)
        })
    });
    let mgr = Arc::new(ConnectionManager::new(
        registry_with(factory),
        one_conn_store(&dir),
    ));
    let a = tokio::spawn({
        let m = mgr.clone();
        async move { m.driver("c1").await.map(|_| ()) }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let b = tokio::spawn({
        let m = mgr.clone();
        async move { m.driver("c1").await.map(|_| ()) }
    });
    assert!(a.await.unwrap().is_err());
    b.await.unwrap().unwrap();
    assert!(mgr.is_connected("c1"));
    mgr.driver("c1").await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn manager_disconnect_closes_driver() {
    let dir = tempfile::tempdir().unwrap();
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, test_ssh());
    let mgr = ConnectionManager::new(reg, one_conn_store(&dir));
    let d = mgr.driver("c1").await.unwrap();
    mgr.disconnect("c1").await.unwrap();
    assert!(d.execute_read("main", "SELECT 1", None).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manager_disconnect_during_connect_does_not_leak_driver() {
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let factory: DriverFactory = Arc::new(move |(cfg, secrets)| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let drv = SqliteDriver::connect(&cfg, &secrets).await?;
            Ok(Arc::new(drv) as Arc<dyn DriverAdapter>)
        })
    });
    let mgr = Arc::new(ConnectionManager::new(
        registry_with(factory),
        one_conn_store(&dir),
    ));
    let a = tokio::spawn({
        let m = mgr.clone();
        async move { m.driver("c1").await.map(|_| ()) }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    mgr.disconnect("c1").await.unwrap();
    assert!(a.await.unwrap().is_err());
    assert!(!mgr.is_connected("c1"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// SQLite driver that counts `close()` calls.
struct CountClose {
    inner: SqliteDriver,
    closes: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl DriverAdapter for CountClose {
    fn engine(&self) -> EngineKind {
        self.inner.engine()
    }
    fn capabilities(&self) -> manta_core::driver::DriverCapabilities {
        self.inner.capabilities()
    }
    async fn list_databases(&self) -> manta_core::Result<Vec<String>> {
        self.inner.list_databases().await
    }
    async fn get_schema(
        &self,
        database: &str,
        object: Option<&str>,
    ) -> manta_core::Result<manta_core::driver::SchemaSummary> {
        self.inner.get_schema(database, object).await
    }
    async fn fetch_page(
        &self,
        database: &str,
        req: PageRequest,
    ) -> manta_core::Result<manta_core::driver::QueryResult> {
        self.inner.fetch_page(database, req).await
    }
    async fn execute_read(
        &self,
        database: &str,
        query: &str,
        limit: Option<usize>,
    ) -> manta_core::Result<manta_core::driver::QueryResult> {
        self.inner.execute_read(database, query, limit).await
    }
    async fn execute_write(
        &self,
        database: &str,
        statement: &str,
    ) -> manta_core::Result<manta_core::driver::QueryResult> {
        self.inner.execute_write(database, statement).await
    }
    async fn apply_edits(
        &self,
        database: &str,
        table: &str,
        edits: &[CellEdit],
    ) -> manta_core::Result<u64> {
        self.inner.apply_edits(database, table, edits).await
    }
    async fn close(&self) -> manta_core::Result<()> {
        self.closes.fetch_add(1, Ordering::SeqCst);
        self.inner.close().await
    }
}

#[tokio::test]
async fn retire_waits_for_holders() {
    let dir = tempfile::tempdir().unwrap();
    let closes = Arc::new(AtomicUsize::new(0));
    let counter = closes.clone();
    let factory: DriverFactory = Arc::new(move |(cfg, secrets)| {
        let closes = counter.clone();
        Box::pin(async move {
            let inner = SqliteDriver::connect(&cfg, &secrets).await?;
            Ok(Arc::new(CountClose { inner, closes }) as Arc<dyn DriverAdapter>)
        })
    });
    let mgr = ConnectionManager::new(registry_with(factory), one_conn_store(&dir));
    let held = mgr.driver("c1").await.unwrap();
    mgr.retire("c1");
    assert!(!mgr.is_connected("c1"));

    // Longer than one poll interval: the held driver must not be closed under us.
    tokio::time::sleep(Duration::from_millis(300)).await;
    held.execute_read("main", "SELECT 1", None).await.unwrap();
    assert_eq!(closes.load(Ordering::SeqCst), 0);

    let fresh = mgr.driver("c1").await.unwrap();
    assert!(!Arc::ptr_eq(&fresh, &held));

    // Once the last holder lets go, the retire task closes the old driver.
    drop(held);
    let start = std::time::Instant::now();
    while closes.load(Ordering::SeqCst) == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "old driver not closed within 1s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(closes.load(Ordering::SeqCst), 1);
    fresh.execute_read("main", "SELECT 1", None).await.unwrap();
}

#[tokio::test]
async fn sqlite_execute_write_counts_every_statement_of_a_batch() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir).await;
    let r = drv
        .execute_write(
            "main",
            "UPDATE users SET age = 1 WHERE id IN (1, 2); DELETE FROM users WHERE id = 4;",
        )
        .await
        .unwrap();
    assert_eq!(r.rows_affected, 3);
    // A batch with no row changes reports zero, not the previous batch's count.
    let r = drv
        .execute_write("main", "CREATE TABLE empty_t(id INTEGER)")
        .await
        .unwrap();
    assert_eq!(r.rows_affected, 0);
}

mod secret_edit {
    use manta_core::connection::{
        ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, SshConfig,
    };
    use manta_drivers::store::{
        ConnectionStore, InMemorySecretStore, SecretEdit, SecretEdits, applicable_secrets,
    };
    use std::path::PathBuf;
    use std::sync::Arc;

    fn store(dir: &tempfile::TempDir) -> ConnectionStore {
        ConnectionStore::new(
            dir.path().join("connections.json"),
            Arc::new(InMemorySecretStore::default()),
        )
    }

    fn pg_key_auth() -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Local);
        cfg.host = Some("db".into());
        cfg.port = Some(5432);
        cfg.ssh = Some(SshConfig {
            host: "bastion".into(),
            port: 22,
            username: "u".into(),
            private_key_path: Some(PathBuf::from("/k")),
            secret_ref: None,
            use_agent: false,
            jump_host: None,
        });
        cfg
    }

    fn secrets() -> ResolvedSecrets {
        ResolvedSecrets {
            password: Some("pw".into()),
            ssh_passphrase: Some("pp".into()),
            ..Default::default()
        }
    }

    #[test]
    fn edit_keeps_untouched_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let saved = store.save(pg_key_auth(), secrets()).unwrap();
        let mut renamed = saved.clone();
        renamed.name = "renamed".into();
        store.update(renamed, SecretEdits::default()).unwrap();
        let got = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(got.password.as_deref(), Some("pw"));
        assert_eq!(got.ssh_passphrase.as_deref(), Some("pp"));
    }

    #[test]
    fn edit_set_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let saved = store.save(pg_key_auth(), secrets()).unwrap();
        let edits = SecretEdits {
            password: SecretEdit::Set("new".into()),
            ssh_passphrase: SecretEdit::Clear,
            ..Default::default()
        };
        let updated = store.update(saved.clone(), edits).unwrap();
        assert_eq!(updated.secret_ref, saved.secret_ref);
        let got = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(got.password.as_deref(), Some("new"));
        assert_eq!(got.ssh_passphrase, None);
    }

    #[test]
    fn inactive_section_secrets_removed() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let mut cfg = pg_key_auth();
        cfg.ssh.as_mut().unwrap().private_key_path = None;
        cfg.tls.enabled = true;
        cfg.tls.client_cert_path = Some(PathBuf::from("/cert.pem"));
        let saved = store
            .save(
                cfg,
                ResolvedSecrets {
                    password: Some("pw".into()),
                    ssh_password: Some("x".into()),
                    tls_client_key_pem: Some("pem".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        // Password auth -> key auth drops the SSH password.
        let mut key_auth = saved.clone();
        key_auth.ssh.as_mut().unwrap().private_key_path = Some(PathBuf::from("/k"));
        let key_auth = store.update(key_auth, SecretEdits::default()).unwrap();
        let got = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(got.ssh_password, None);
        assert_eq!(got.tls_client_key_pem.as_deref(), Some("pem"));

        // Disabling SSH drops the passphrase; disabling TLS drops the client key.
        let mut ssh_off = key_auth.clone();
        ssh_off.ssh = None;
        let edits = SecretEdits {
            ssh_passphrase: SecretEdit::Set("pp".into()),
            ..Default::default()
        };
        let ssh_off = store.update(ssh_off, edits).unwrap();
        assert_eq!(
            store.resolve_secrets(&saved.id).unwrap().ssh_passphrase,
            None
        );
        let mut tls_off = ssh_off;
        tls_off.tls.enabled = false;
        store.update(tls_off, SecretEdits::default()).unwrap();
        let got = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(got.tls_client_key_pem, None);
        assert_eq!(got.password.as_deref(), Some("pw"));
    }

    #[test]
    fn tls_client_key_dropped_without_client_cert() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let mut cfg = pg_key_auth();
        cfg.tls.enabled = true;
        cfg.tls.client_cert_path = Some(PathBuf::from("/cert.pem"));
        let saved = store
            .save(
                cfg,
                ResolvedSecrets {
                    password: Some("pw".into()),
                    tls_client_key_pem: Some("pem".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        // mTLS -> CA-only TLS: the client key no longer applies.
        let mut ca_only = saved.clone();
        ca_only.tls.client_cert_path = None;
        store.update(ca_only, SecretEdits::default()).unwrap();
        let got = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(got.tls_client_key_pem, None);
        assert_eq!(got.password.as_deref(), Some("pw"));
    }

    #[test]
    fn file_engine_keeps_only_sqlcipher() {
        let cfg = ConnectionConfig::new("f", EngineKind::Sqlite, EnvTag::Local);
        let all = ResolvedSecrets {
            password: Some("a".into()),
            sqlcipher_key: Some("k".into()),
            ssh_password: Some("b".into()),
            ssh_passphrase: Some("c".into()),
            jump_ssh_password: Some("j1".into()),
            jump_ssh_passphrase: Some("j2".into()),
            tls_client_key_pem: Some("d".into()),
            ..Default::default()
        };
        let got = applicable_secrets(&cfg, all);
        assert_eq!(
            got,
            ResolvedSecrets {
                sqlcipher_key: Some("k".into()),
                ..Default::default()
            }
        );
    }

    #[test]
    fn secret_edit_debug_redacts() {
        let s = format!("{:?}", SecretEdit::Set("hunter2".into()));
        assert!(!s.contains("hunter2"));
        let s = format!(
            "{:?}",
            SecretEdits {
                password: SecretEdit::Set("hunter2".into()),
                ..Default::default()
            }
        );
        assert!(!s.contains("hunter2"));
    }

    #[test]
    fn jump_and_agent_applicable_secrets_cleanup() {
        use manta_core::connection::SshJumpConfig;

        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let mut cfg = pg_key_auth();
        cfg.ssh.as_mut().unwrap().jump_host = Some(SshJumpConfig {
            host: "hop1".into(),
            port: 22,
            username: "bastion".into(),
            private_key_path: None,
            use_agent: false,
        });
        let saved = store
            .save(
                cfg,
                ResolvedSecrets {
                    password: Some("dbpw".into()),
                    ssh_passphrase: Some("pp".into()),
                    jump_ssh_password: Some("jpw".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let got = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(got.jump_ssh_password.as_deref(), Some("jpw"));

        // Switch both hops to SSH agent: target passphrase and jump password are dropped.
        let mut agent_cfg = saved.clone();
        let ssh = agent_cfg.ssh.as_mut().unwrap();
        ssh.use_agent = true;
        ssh.private_key_path = None;
        ssh.jump_host.as_mut().unwrap().use_agent = true;
        store.update(agent_cfg, SecretEdits::default()).unwrap();
        let got = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(got.password.as_deref(), Some("dbpw"));
        assert_eq!(got.ssh_passphrase, None);
        assert_eq!(got.jump_ssh_password, None);
    }
}

/// A manager with the built-in drivers and an empty store.
fn builtin_manager(dir: &tempfile::TempDir) -> ConnectionManager {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, test_ssh());
    let store = ConnectionStore::new(
        dir.path().join("connections.json"),
        Arc::new(InMemorySecretStore::default()),
    );
    ConnectionManager::new(reg, Arc::new(store))
}

#[tokio::test]
async fn test_connects_to_existing_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let cfg = sqlite_cfg("t", path);
    SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();
    let mgr = builtin_manager(&dir);
    let outcome = mgr
        .test(cfg.clone(), ResolvedSecrets::default())
        .await
        .unwrap();
    assert!(matches!(outcome, TestOutcome::Connected { .. }));
    assert!(!mgr.is_connected(&cfg.id));
}

#[tokio::test]
async fn test_missing_file_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new.db");
    let mgr = builtin_manager(&dir);
    let outcome = mgr
        .test(sqlite_cfg("n", path.clone()), ResolvedSecrets::default())
        .await
        .unwrap();
    assert_eq!(outcome, TestOutcome::FileMissing);
    assert!(!path.exists());
}

#[tokio::test]
async fn test_missing_directory_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = builtin_manager(&dir);
    let cfg = sqlite_cfg("m", dir.path().join("nope").join("x.db"));
    assert!(mgr.test(cfg, ResolvedSecrets::default()).await.is_err());
    assert!(!dir.path().join("nope").exists());
}

mod metadata_and_batch_store {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PanicSecretStore;
    impl SecretStore for PanicSecretStore {
        fn get(&self, _key: &str) -> manta_core::Result<Option<String>> {
            panic!("SecretStore::get must not be called")
        }
        fn set(&self, _key: &str, _value: &str) -> manta_core::Result<()> {
            panic!("SecretStore::set must not be called")
        }
        fn delete(&self, _key: &str) -> manta_core::Result<()> {
            panic!("SecretStore::delete must not be called")
        }
    }

    struct FailAfterNSecretStore {
        inner: InMemorySecretStore,
        fail_on_set: usize,
        sets: AtomicUsize,
    }

    impl FailAfterNSecretStore {
        fn new(fail_on_set: usize) -> Self {
            Self {
                inner: InMemorySecretStore::default(),
                fail_on_set,
                sets: AtomicUsize::new(0),
            }
        }
    }

    impl SecretStore for FailAfterNSecretStore {
        fn get(&self, key: &str) -> manta_core::Result<Option<String>> {
            self.inner.get(key)
        }
        fn set(&self, key: &str, value: &str) -> manta_core::Result<()> {
            let n = self.sets.fetch_add(1, Ordering::SeqCst);
            if n == self.fail_on_set {
                return Err(manta_core::MantaError::Auth(
                    "injected secret store failure".into(),
                ));
            }
            self.inner.set(key, value)
        }
        fn delete(&self, key: &str) -> manta_core::Result<()> {
            self.inner.delete(key)
        }
    }

    #[test]
    fn update_metadata_never_touches_secret_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let seed_secrets = Arc::new(InMemorySecretStore::default());
        let seed_store = ConnectionStore::new(path.clone(), seed_secrets);
        let mut cfg = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        let saved = seed_store
            .save(
                cfg,
                ResolvedSecrets {
                    password: Some("s3cr3t".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let store = ConnectionStore::new(path, Arc::new(PanicSecretStore));
        let updated = store
            .update_metadata(&saved.id, |c| {
                c.favorite = true;
                c.group = Some("Work".into());
                c.tags = vec!["billing".into()];
            })
            .unwrap()
            .unwrap();
        assert!(updated.favorite);
        assert_eq!(updated.group.as_deref(), Some("Work"));
        assert_eq!(updated.tags, vec!["billing".to_string()]);
        assert_eq!(updated.secret_ref, saved.secret_ref);
        assert!(store.update_metadata("missing", |_| {}).unwrap().is_none());
    }

    #[test]
    fn save_batch_writes_all_and_rolls_back_only_new_secrets_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let secrets = Arc::new(FailAfterNSecretStore::new(2)); // 0=seed, 1=item1 ok, 2=item2 fails
        let store = ConnectionStore::new(path.clone(), secrets.clone());

        let mut existing = ConnectionConfig::new("existing", EngineKind::Postgres, EnvTag::Local);
        existing.host = Some("db0".into());
        let existing = store
            .save(
                existing,
                ResolvedSecrets {
                    password: Some("keep-me".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let existing_ref = existing.secret_ref.clone().unwrap();

        // Batch overwrites existing + adds a second item that fails secret write.
        let mut replacement = existing.clone();
        replacement.name = "replaced".into();
        let mut second = ConnectionConfig::new("second", EngineKind::Postgres, EnvTag::Prod);
        second.host = Some("db2".into());
        let err = store.save_batch(vec![
            (
                replacement,
                ResolvedSecrets {
                    password: Some("new-pw".into()),
                    ..Default::default()
                },
            ),
            (
                second,
                ResolvedSecrets {
                    password: Some("pw2".into()),
                    ..Default::default()
                },
            ),
        ]);
        assert!(err.is_err());

        // Pre-existing config and its secret must remain completely intact!
        let list = store.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "existing");
        assert_eq!(list[0].secret_ref.as_deref(), Some(existing_ref.as_str()));
        assert_eq!(
            store.resolve_secrets(&existing.id).unwrap().password.as_deref(),
            Some("keep-me")
        );

        // Now a successful batch with empty + non-empty secrets.
        let ok_secrets = Arc::new(InMemorySecretStore::default());
        let ok_store = ConnectionStore::new(dir.path().join("batch.json"), ok_secrets);
        let mut c1 = ConnectionConfig::new("no-pw", EngineKind::Postgres, EnvTag::Local);
        c1.host = Some("h1".into());
        let mut c2 = ConnectionConfig::new("with-pw", EngineKind::Postgres, EnvTag::Staging);
        c2.host = Some("h2".into());
        let saved = ok_store
            .save_batch(vec![
                (c1, ResolvedSecrets::default()),
                (
                    c2,
                    ResolvedSecrets {
                        password: Some("secret-2".into()),
                        ..Default::default()
                    },
                ),
            ])
            .unwrap();
        assert_eq!(saved.len(), 2);
        assert!(saved[0].secret_ref.is_none());
        assert!(saved[1].secret_ref.is_some());
        assert_eq!(
            ok_store.resolve_secrets(&saved[1].id).unwrap().password.as_deref(),
            Some("secret-2")
        );
    }

    #[test]
    fn save_batch_skips_keyring_when_all_secrets_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConnectionStore::new(
            dir.path().join("empty-secrets.json"),
            Arc::new(PanicSecretStore),
        );
        let mut c = ConnectionConfig::new("sq", EngineKind::Sqlite, EnvTag::Local);
        c.file_path = Some(dir.path().join("a.db"));
        let saved = store
            .save_batch(vec![(c, ResolvedSecrets::default())])
            .unwrap();
        assert_eq!(saved.len(), 1);
        assert!(store.save_batch(Vec::new()).unwrap().is_empty());
    }

    #[tokio::test]
    async fn maintenance_guard_disconnects_blocks_driver_and_restores_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("maint.db");
        let store = Arc::new(ConnectionStore::new(
            dir.path().join("connections.json"),
            Arc::new(InMemorySecretStore::default()),
        ));
        let cfg = sqlite_cfg("m1", db_path);
        store.save(cfg.clone(), ResolvedSecrets::default()).unwrap();

        let mut reg = DriverRegistry::new();
        register_builtin_drivers(&mut reg, test_ssh());
        let mgr = ConnectionManager::new(reg, store);

        // Initially connects cleanly.
        let _drv = mgr.driver("m1").await.unwrap();
        assert!(mgr.is_connected("m1"));
        drop(_drv);

        // Entering maintenance disconnects and blocks concurrent driver() and nested maintenance.
        let guard = mgr.begin_maintenance("m1").await.unwrap();
        assert!(!mgr.is_connected("m1"));
        assert!(mgr.driver("m1").await.is_err());
        assert!(mgr.begin_maintenance("m1").await.is_err());

        // Dropping the guard re-enables driver acquisition.
        drop(guard);
        let drv2 = mgr.driver("m1").await.unwrap();
        assert!(mgr.is_connected("m1"));
        let _ = drv2.close().await;
    }

    #[tokio::test]
    async fn sqlite_view_definition_returns_create_view_and_none_for_missing() {
        let dir = tempfile::tempdir().unwrap();
        let drv = open(&dir).await;
        let ddl = drv
            .view_definition("main", None, "v_users")
            .await
            .unwrap()
            .expect("v_users view definition");
        assert!(ddl.to_ascii_uppercase().contains("CREATE VIEW"), "{ddl}");
        assert!(ddl.contains("v_users"), "{ddl}");
        assert_eq!(
            drv.view_definition("main", None, "no_such_view")
                .await
                .unwrap(),
            None
        );
    }
}
