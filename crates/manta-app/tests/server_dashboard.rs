use manta_app::server_dashboard::{
    MaintenanceOp, MaintenanceScope, build_maintenance_sql, check_maintenance_access,
};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::DriverAdapter as _;
use manta_drivers::sqlite::SqliteDriver;

#[tokio::test]
async fn sqlite_maintenance_ops_run_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("maint.db");
    let mut cfg = ConnectionConfig::new("local", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(db_path);

    let driver = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();
    driver
        .execute_write("main", "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT)")
        .await
        .unwrap();
    driver
        .execute_write("main", "INSERT INTO items (name) VALUES ('a'), ('b')")
        .await
        .unwrap();

    for op in [MaintenanceOp::Vacuum, MaintenanceOp::Analyze] {
        assert!(check_maintenance_access(AccessMode::ApprovalRequired, op).is_ok());
        let sql =
            build_maintenance_sql(EngineKind::Sqlite, op, &MaintenanceScope::Database, "main")
                .unwrap();
        driver.execute_write("main", &sql).await.unwrap();
    }

    // Read-only integrity_check runs via execute_read and returns "ok".
    assert!(check_maintenance_access(AccessMode::ReadOnly, MaintenanceOp::IntegrityCheck).is_ok());
    let sql = build_maintenance_sql(
        EngineKind::Sqlite,
        MaintenanceOp::IntegrityCheck,
        &MaintenanceScope::Database,
        "main",
    )
    .unwrap();
    let res = driver.execute_read("main", &sql, Some(10)).await.unwrap();
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0][0].to_string(), "ok");
}
