use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{DriverAdapter, RoutineDefinition, RoutineInfo, RoutineKind};
use manta_drivers::sqlite::SqliteDriver;

async fn open(dir: &tempfile::TempDir, with_triggers: bool) -> SqliteDriver {
    let mut cfg = ConnectionConfig::new("t", EngineKind::Sqlite, EnvTag::Local);
    cfg.id = "t".into();
    cfg.file_path = Some(dir.path().join("t.db"));
    let drv = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();
    let mut sql = String::from("CREATE TABLE orders(id INTEGER PRIMARY KEY, total INTEGER);");
    if with_triggers {
        sql.push_str(
            "CREATE TRIGGER orders_audit AFTER INSERT ON orders BEGIN SELECT 1; END;
             CREATE TRIGGER \"Order Audit\" AFTER DELETE ON orders BEGIN SELECT 1; END;",
        );
    }
    drv.execute_write("main", &sql).await.unwrap();
    drv
}

fn trigger(name: &str) -> RoutineInfo {
    RoutineInfo {
        kind: RoutineKind::Trigger,
        schema: Some("main".into()),
        name: name.into(),
        signature: None,
        table: Some("orders".into()),
    }
}

#[tokio::test]
async fn sqlite_lists_triggers() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir, true).await;
    assert_eq!(
        drv.list_routines("main").await.unwrap(),
        vec![trigger("Order Audit"), trigger("orders_audit")]
    );
}

#[tokio::test]
async fn sqlite_routine_definition_returns_sql() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir, true).await;
    let d: RoutineDefinition = drv
        .routine_definition("main", &trigger("Order Audit"))
        .await
        .unwrap()
        .unwrap();
    assert!(d.ddl.unwrap().starts_with("CREATE TRIGGER \"Order Audit\""));
    assert_eq!(
        d.properties,
        vec![("table".to_string(), "orders".to_string())]
    );
}

#[tokio::test]
async fn sqlite_routine_definition_missing_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir, true).await;
    drv.execute_write("main", "DROP TRIGGER orders_audit")
        .await
        .unwrap();
    assert!(
        drv.routine_definition("main", &trigger("orders_audit"))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn sqlite_no_triggers_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let drv = open(&dir, false).await;
    assert!(drv.list_routines("main").await.unwrap().is_empty());
}
