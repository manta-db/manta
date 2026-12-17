use std::sync::Arc;
use std::time::Duration;

use manta_app::server_dashboard::{
    MaintenanceOp, MaintenanceScope, SessionAction, build_maintenance_sql,
    build_session_action_sql, check_maintenance_access, check_session_action, metrics_query,
    optional_status_query, parse_metrics, parse_sessions, sessions_query,
};
use manta_core::connection::{
    AccessMode, ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, TunnelCommandConfig,
};
use manta_core::driver::DriverAdapter as _;
use manta_drivers::duckdb::DuckDbDriver;
use manta_drivers::mysql::MySqlDriver;
use manta_drivers::postgres::PostgresDriver;
use manta_drivers::sqlite::SqliteDriver;
use manta_drivers::ssh::SshTunnelManager;

fn ssh_manager() -> Arc<SshTunnelManager> {
    Arc::new(SshTunnelManager::new(
        vec![],
        std::env::temp_dir().join("manta-app-test-kh"),
    ))
}

fn config_from_url(url: &str, engine: EngineKind) -> (ConnectionConfig, ResolvedSecrets) {
    let rest = url.split_once("://").expect("scheme").1;
    let (auth, hostdb) = rest.split_once('@').expect("user:pass@host");
    let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
    let (hostport, db) = hostdb.split_once('/').unwrap_or((hostdb, ""));
    let (host, port) = hostport.split_once(':').expect("host:port");
    let mut cfg = ConnectionConfig::new("live", engine, EnvTag::Local);
    cfg.host = Some(host.into());
    cfg.port = Some(port.parse().unwrap());
    cfg.username = Some(user.into());
    cfg.default_database = (!db.is_empty()).then(|| db.to_string());
    let secrets = ResolvedSecrets {
        password: (!pass.is_empty()).then(|| pass.into()),
        ..Default::default()
    };
    (cfg, secrets)
}

fn tunnel_forward_command(dir: &std::path::Path) -> TunnelCommandConfig {
    let py = "\
import socket, sys, threading
lp, rh, rp = int(sys.argv[1]), sys.argv[2], int(sys.argv[3])
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(('127.0.0.1', lp))
srv.listen(16)
def pipe(a, b):
    try:
        while True:
            d = a.recv(8192)
            if not d: break
            b.sendall(d)
    except OSError:
        pass
    finally:
        try: a.close()
        except OSError: pass
        try: b.close()
        except OSError: pass
while True:
    c, _ = srv.accept()
    r = socket.create_connection((rh, rp), timeout=5)
    threading.Thread(target=pipe, args=(c, r), daemon=True).start()
    threading.Thread(target=pipe, args=(r, c), daemon=True).start()
";
    let script = dir.join("fwd.py");
    std::fs::write(&script, py).unwrap();
    TunnelCommandConfig {
        command: format!(
            "python3 {} {{local_port}} {{remote_host}} {{remote_port}}",
            script.display()
        ),
        local_port: None,
        ready_timeout_secs: 5,
    }
}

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

#[tokio::test]
async fn duckdb_maintenance_ops_run_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("maint.duckdb");
    let mut cfg = ConnectionConfig::new("duck", EngineKind::DuckDb, EnvTag::Local);
    cfg.file_path = Some(db_path);

    let driver = DuckDbDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();
    driver
        .execute_write(
            "main",
            "CREATE TABLE metrics (id INTEGER PRIMARY KEY, val DOUBLE); INSERT INTO metrics VALUES (1, 1.5), (2, 2.5);",
        )
        .await
        .unwrap();

    for (op, scope) in [
        (MaintenanceOp::Checkpoint, MaintenanceScope::Database),
        (MaintenanceOp::Vacuum, MaintenanceScope::Database),
        (MaintenanceOp::Analyze, MaintenanceScope::Database),
        (MaintenanceOp::Vacuum, MaintenanceScope::Table("metrics".into())),
        (MaintenanceOp::Analyze, MaintenanceScope::Table("metrics".into())),
    ] {
        assert!(check_maintenance_access(AccessMode::ApprovalRequired, op).is_ok());
        let sql = build_maintenance_sql(EngineKind::DuckDb, op, &scope, "main").unwrap();
        driver.execute_write("main", &sql).await.unwrap();
    }
    driver.close().await.unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_PG_URL"]
async fn live_pg_server_dashboard_cancel_maintenance_and_command_tunnel() {
    let url = std::env::var("MANTA_TEST_PG_URL").expect("MANTA_TEST_PG_URL");
    let (mut cfg, secrets) = config_from_url(&url, EngineKind::Postgres);
    let db = cfg
        .default_database
        .clone()
        .unwrap_or_else(|| "postgres".into());

    // Verify Custom Command Tunnel end-to-end against live Postgres.
    let tunnel_dir = tempfile::tempdir().unwrap();
    cfg.tunnel_command = Some(tunnel_forward_command(tunnel_dir.path()));
    let tunneled = PostgresDriver::connect(&cfg, &secrets, ssh_manager())
        .await
        .expect("connect via custom tunnel");
    let ping = tunneled.execute_read(&db, "SELECT 42", None).await.unwrap();
    assert_eq!(ping.rows[0][0].to_string(), "42");
    tunneled.close().await.unwrap();

    cfg.tunnel_command = None;
    let driver = Arc::new(
        PostgresDriver::connect(&cfg, &secrets, ssh_manager())
            .await
            .expect("connect pg"),
    );

    // 1. Sessions + metrics parsing.
    let s_res = driver
        .execute_read(&db, sessions_query(EngineKind::Postgres).unwrap(), None)
        .await
        .unwrap();
    let sessions = parse_sessions(EngineKind::Postgres, &s_res);
    assert!(!sessions.is_empty());
    assert!(sessions.iter().any(|s| s.is_self));

    let m_res = driver
        .execute_read(&db, metrics_query(EngineKind::Postgres).unwrap(), None)
        .await
        .unwrap();
    let metrics = parse_metrics(EngineKind::Postgres, &sessions, Some(&m_res), None);
    assert!(metrics.max_connections.unwrap_or(0) > 0);
    assert!(metrics.uptime_secs.is_some());
    assert!(metrics.server_version.as_deref().is_some_and(|v| !v.is_empty()));
    assert!(metrics.extra.iter().any(|(k, _)| k == "Cache hit"));
    assert!(metrics.extra.iter().any(|(k, _)| k == "DB size"));

    // 2. Spawn a sleeping backend and cancel it using build_session_action_sql.
    let sleeper_driver = PostgresDriver::connect(&cfg, &secrets, ssh_manager())
        .await
        .expect("connect sleeper");
    let db_sleep = db.clone();
    let sleeper = tokio::spawn(async move {
        let res = sleeper_driver
            .execute_write(&db_sleep, "SELECT pg_sleep(15), 'manta_cancel_probe'")
            .await;
        let _ = sleeper_driver.close().await;
        res
    });

    let mut target_pid = None;
    let mut last_sessions = Vec::new();
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let s_res = driver
            .execute_read(&db, sessions_query(EngineKind::Postgres).unwrap(), None)
            .await
            .unwrap();
        let sessions = parse_sessions(EngineKind::Postgres, &s_res);
        // Active queries must sort ahead of NULL-state background workers.
        assert!(
            sessions.first().is_some_and(|s| s.is_active),
            "expected active session first, got {:?}",
            sessions.first()
        );
        if let Some(s) = sessions
            .iter()
            .find(|s| !s.is_self && s.query.contains("manta_cancel_probe"))
        {
            assert!(check_session_action(AccessMode::ApprovalRequired, s.is_self).is_ok());
            target_pid = Some(s.id.clone());
            break;
        }
        last_sessions = sessions;
    }
    let pid = target_pid.unwrap_or_else(|| {
        panic!("did not observe sleeping pg session; last_sessions={last_sessions:#?}")
    });
    let cancel_sql =
        build_session_action_sql(EngineKind::Postgres, SessionAction::CancelQuery, &pid).unwrap();
    driver.execute_write(&db, &cancel_sql).await.unwrap();
    let sleep_result = tokio::time::timeout(Duration::from_secs(5), sleeper)
        .await
        .expect("sleeper did not abort in time")
        .unwrap();
    assert!(sleep_result.is_err(), "expected cancelled pg_sleep error");

    // 3. Maintenance ops on a scratch table.
    let tbl = format!("manta_maint_{}", uuid::Uuid::new_v4().simple());
    driver
        .execute_write(
            &db,
            &format!("CREATE TABLE public.\"{tbl}\" (id INT PRIMARY KEY, v TEXT)"),
        )
        .await
        .unwrap();
    driver
        .execute_write(&db, &format!("INSERT INTO public.\"{tbl}\" VALUES (1, 'a')"))
        .await
        .unwrap();
    for op in [
        MaintenanceOp::VacuumAnalyze,
        MaintenanceOp::Vacuum,
        MaintenanceOp::Analyze,
        MaintenanceOp::Reindex,
    ] {
        let sql = build_maintenance_sql(
            EngineKind::Postgres,
            op,
            &MaintenanceScope::Table(format!("public.{tbl}")),
            &db,
        )
        .unwrap();
        driver.execute_write(&db, &sql).await.unwrap();
    }
    driver
        .execute_write(&db, &format!("DROP TABLE IF EXISTS public.\"{tbl}\""))
        .await
        .unwrap();
    driver.close().await.unwrap();
}

#[tokio::test]
#[ignore = "needs MANTA_TEST_MYSQL_URL"]
async fn live_mysql_or_mariadb_server_dashboard_cancel_maintenance_and_command_tunnel() {
    let url = std::env::var("MANTA_TEST_MYSQL_URL").expect("MANTA_TEST_MYSQL_URL");
    let engine = match std::env::var("MANTA_TEST_MYSQL_ENGINE").as_deref() {
        Ok("mariadb") => EngineKind::MariaDb,
        _ => EngineKind::MySql,
    };
    let (mut cfg, secrets) = config_from_url(&url, engine);
    let db = cfg
        .default_database
        .clone()
        .unwrap_or_else(|| "test".into());

    // Verify Custom Command Tunnel end-to-end against live MySQL / MariaDB.
    let tunnel_dir = tempfile::tempdir().unwrap();
    cfg.tunnel_command = Some(tunnel_forward_command(tunnel_dir.path()));
    let tunneled = MySqlDriver::connect(&cfg, &secrets, ssh_manager())
        .await
        .expect("connect via custom tunnel");
    let ping = tunneled.execute_read(&db, "SELECT 42", None).await.unwrap();
    assert_eq!(ping.rows[0][0].to_string(), "42");
    tunneled.close().await.unwrap();

    cfg.tunnel_command = None;
    let driver = Arc::new(
        MySqlDriver::connect(&cfg, &secrets, ssh_manager())
            .await
            .expect("connect mysql/mariadb"),
    );

    // 1. Sessions + primary & optional status metrics parsing.
    let s_res = driver
        .execute_read(&db, sessions_query(engine).unwrap(), None)
        .await
        .unwrap();
    let sessions = parse_sessions(engine, &s_res);
    assert!(!sessions.is_empty());
    assert!(sessions.iter().any(|s| s.is_self));

    let m_res = driver
        .execute_read(&db, metrics_query(engine).unwrap(), None)
        .await
        .unwrap();
    let st_res = driver
        .execute_read(&db, optional_status_query(engine).unwrap(), None)
        .await
        .ok();
    let metrics = parse_metrics(engine, &sessions, Some(&m_res), st_res.as_ref());
    assert!(metrics.max_connections.unwrap_or(0) > 0);
    assert!(metrics.server_version.as_deref().is_some_and(|v| !v.is_empty()));
    assert!(
        metrics.uptime_secs.is_some(),
        "expected uptime from optional_status_query on {engine:?}"
    );

    // 2. Spawn a sleeping query and cancel it with KILL QUERY.
    let sleeper_driver = MySqlDriver::connect(&cfg, &secrets, ssh_manager())
        .await
        .expect("connect sleeper");
    let db_sleep = db.clone();
    let sleeper = tokio::spawn(async move {
        let res = sleeper_driver
            .execute_read(&db_sleep, "SELECT SLEEP(15) AS manta_cancel_probe", None)
            .await;
        let _ = sleeper_driver.close().await;
        res
    });

    let mut target_id = None;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let s_res = driver
            .execute_read(&db, sessions_query(engine).unwrap(), None)
            .await
            .unwrap();
        let sessions = parse_sessions(engine, &s_res);
        if let Some(s) = sessions
            .iter()
            .find(|s| !s.is_self && s.query.contains("manta_cancel_probe"))
        {
            assert!(check_session_action(AccessMode::ApprovalRequired, s.is_self).is_ok());
            target_id = Some(s.id.clone());
            break;
        }
    }
    let id = target_id.expect("did not observe sleeping mysql/mariadb session");
    let cancel_sql = build_session_action_sql(engine, SessionAction::CancelQuery, &id).unwrap();
    driver.execute_write(&db, &cancel_sql).await.unwrap();
    // MySQL/MariaDB SLEEP() interrupted by KILL QUERY finishes immediately (either error or returning 1).
    tokio::time::timeout(Duration::from_secs(5), sleeper)
        .await
        .expect("sleeper did not return promptly after KILL QUERY")
        .unwrap()
        .ok();

    // 3. Maintenance ops on a scratch table.
    let tbl = format!("manta_maint_{}", uuid::Uuid::new_v4().simple());
    driver
        .execute_write(
            &db,
            &format!("CREATE TABLE `{tbl}` (id INT PRIMARY KEY, v VARCHAR(32))"),
        )
        .await
        .unwrap();
    driver
        .execute_write(&db, &format!("INSERT INTO `{tbl}` VALUES (1, 'a')"))
        .await
        .unwrap();
    for op in [
        MaintenanceOp::Analyze,
        MaintenanceOp::OptimizeTable,
        MaintenanceOp::CheckTable,
    ] {
        let sql = build_maintenance_sql(
            engine,
            op,
            &MaintenanceScope::Table(tbl.clone()),
            &db,
        )
        .unwrap();
        driver.execute_write(&db, &sql).await.unwrap();
    }
    driver
        .execute_write(&db, &format!("DROP TABLE IF EXISTS `{tbl}`"))
        .await
        .unwrap();
    driver.close().await.unwrap();
}
