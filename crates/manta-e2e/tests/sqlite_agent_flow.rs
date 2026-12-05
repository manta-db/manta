#![cfg(unix)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use manta_bridge::{BridgeConfig, BridgeServer, SessionScope};
use manta_core::approval::{ApprovalDecision, ApprovalManager};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::DriverRegistry;
use manta_drivers::manager::ConnectionManager;
use manta_drivers::register_builtin_drivers;
use manta_drivers::ssh::SshTunnelManager;
use manta_drivers::store::{ConnectionStore, InMemorySecretStore};
use serde_json::Value as Json;

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

/// Runs the CLI in-process on a blocking thread (it uses a blocking `UnixStream`).
async fn cli(vars: &HashMap<String, String>, args: &[&str]) -> Out {
    let mut argv = vec!["manta".to_string()];
    argv.extend(args.iter().map(|s| s.to_string()));
    let vars = vars.clone();
    tokio::task::spawn_blocking(move || {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = manta_cli::run(argv, &vars, &mut out, &mut err);
        Out {
            code,
            stdout: String::from_utf8(out).unwrap(),
            stderr: String::from_utf8(err).unwrap(),
        }
    })
    .await
    .unwrap()
}

fn json_of(o: &Out) -> Json {
    serde_json::from_str(&o.stdout).unwrap_or_else(|e| panic!("bad json {e}: {}", o.stdout))
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_flow_with_resumable_approval() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("shop.db");
    {
        let c = rusqlite::Connection::open(&db_path).unwrap();
        c.execute_batch(
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, status TEXT NOT NULL);
             INSERT INTO orders VALUES (1, 'new'), (2, 'new'), (3, 'new');
             CREATE TABLE update_counter (n INTEGER NOT NULL);
             INSERT INTO update_counter VALUES (0);
             CREATE TRIGGER orders_upd AFTER UPDATE ON orders
             BEGIN UPDATE update_counter SET n = n + 1; END;",
        )
        .unwrap();
    }

    // Real connection store (temp config, in-memory secrets), registry and manager.
    let store = Arc::new(ConnectionStore::new(
        dir.path().join("connections.json"),
        Arc::new(InMemorySecretStore::default()),
    ));
    let mut cfg = ConnectionConfig::new("shop", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(db_path.clone());
    cfg.access_mode = AccessMode::ApprovalRequired;
    let cfg = store.save(cfg, ResolvedSecrets::default()).unwrap();

    let mut registry = DriverRegistry::new();
    register_builtin_drivers(
        &mut registry,
        Arc::new(SshTunnelManager::new(
            vec![dir.path().join("known_hosts")],
            dir.path().join("trust.json"),
        )),
    );
    let manager = Arc::new(ConnectionManager::new(registry, store));

    let approvals = ApprovalManager::new(Duration::from_secs(60));
    let socket = dir.path().join("manta.sock");
    let (handle, _events) = BridgeServer::start(
        BridgeConfig::new(socket.clone()),
        manager.clone(),
        approvals.clone(),
    )
    .await
    .unwrap();
    let token = handle.issue_token(SessionScope {
        connection_id: cfg.id.clone(),
        connection_name: cfg.name.clone(),
        engine: EngineKind::Sqlite,
        env_tag: EnvTag::Local,
        database: "main".into(),
        access_mode: AccessMode::ApprovalRequired,
        agent_session_id: "s1".into(),
        agent_name: "claude".into(),
        agent_query_timeout_secs: cfg.agent_query_timeout_secs,
    });
    let vars: HashMap<String, String> = [
        ("MANTA_SOCKET", socket.to_string_lossy().into_owned()),
        ("MANTA_TOKEN", token),
        ("MANTA_WAIT_SECS", "1".to_string()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();

    // Real schema.
    let s = cli(&vars, &["schema", "orders", "--json"]).await;
    assert_eq!(s.code, 0, "{}", s.stderr);
    assert!(
        s.stdout.contains("\"id\"") && s.stdout.contains("\"status\""),
        "{}",
        s.stdout
    );

    // Real read.
    let q = cli(&vars, &["query", "SELECT count(*) FROM orders", "--json"]).await;
    assert_eq!(q.code, 0, "{}", q.stderr);
    assert_eq!(json_of(&q)["rows"][0][0]["Int"], 3, "{}", q.stdout);

    // Mutate waits 1 s, nobody decides -> exit 3 with the resume hint.
    let m = cli(
        &vars,
        &[
            "mutate",
            "UPDATE orders SET status='paid' WHERE id=1",
            "--reason",
            "r",
            "--preview",
            "SELECT id,status FROM orders WHERE id=1",
        ],
    )
    .await;
    assert_eq!(m.code, 3, "stdout {} stderr {}", m.stdout, m.stderr);
    let id = m
        .stdout
        .split("manta wait ")
        .nth(1)
        .expect("wait hint on stdout")
        .trim()
        .to_string();

    // The captured preview shows the real row.
    let rec = approvals.get(&id).await.expect("record");
    let preview = rec.request.preview.expect("preview captured");
    assert_eq!(preview.result.rows.len(), 1);
    let shown = serde_json::to_string(&preview.result.rows).unwrap();
    assert!(shown.contains("new"), "{shown}");

    // Nothing ran before approval.
    let check = |sql: &str| -> String {
        let c = rusqlite::Connection::open(&db_path).unwrap();
        c.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap()
    };
    assert_eq!(check("SELECT status FROM orders WHERE id=1"), "new");

    approvals
        .decide(&id, ApprovalDecision::Approve)
        .await
        .unwrap();

    // The mutate above needs the 1 s wait to time out; after approval give `wait` room for
    // a loaded machine, so it sees the outcome instead of timing out (exit 3).
    let mut resume_vars = vars.clone();
    resume_vars.insert("MANTA_WAIT_SECS".into(), "10".into());
    let w1 = cli(&resume_vars, &["wait", &id]).await;
    assert_eq!(w1.code, 0, "stdout {} stderr {}", w1.stdout, w1.stderr);
    assert_eq!(check("SELECT status FROM orders WHERE id=1"), "paid");
    assert_eq!(check("SELECT CAST(n AS TEXT) FROM update_counter"), "1");

    // Resuming again returns the same stored result without re-executing.
    let w2 = cli(&resume_vars, &["wait", &id]).await;
    assert_eq!(w2.code, 0, "stdout {} stderr {}", w2.stdout, w2.stderr);
    assert_eq!(w1.stdout, w2.stdout);
    assert_eq!(check("SELECT CAST(n AS TEXT) FROM update_counter"), "1");

    handle.shutdown().await;
}
