use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use manta_bridge::{BridgeConfig, BridgeHandle, BridgeServer, SessionScope};
use manta_core::Result;
use manta_core::approval::{ApprovalDecision, ApprovalManager};
use manta_core::connection::{AccessMode, EngineKind, EnvTag};
use manta_core::driver::{
    CellEdit, ColumnInfo, DriverAdapter, DriverCapabilities, DriverProvider, PageRequest,
    QueryResult, SchemaSummary, Value,
};
use manta_core::ipc::{UiEvent, WorkspaceConnectionInfo};
use serde_json::{Value as Json, json};
use tokio::sync::mpsc::UnboundedReceiver;

struct Mock;

#[async_trait]
impl DriverAdapter for Mock {
    fn engine(&self) -> EngineKind {
        EngineKind::Postgres
    }
    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities::default()
    }
    async fn list_databases(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }
    async fn get_schema(&self, database: &str, _object: Option<&str>) -> Result<SchemaSummary> {
        Ok(SchemaSummary {
            database: database.to_string(),
            objects: vec![],
        })
    }
    async fn fetch_page(&self, _d: &str, _r: PageRequest) -> Result<QueryResult> {
        Ok(QueryResult::default())
    }
    async fn execute_read(&self, _d: &str, _q: &str, _l: Option<usize>) -> Result<QueryResult> {
        Ok(QueryResult {
            columns: vec![ColumnInfo {
                name: "n".into(),
                data_type: "int4".into(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            rows: vec![vec![Value::Int(1)]],
            ..Default::default()
        })
    }
    async fn execute_write(&self, _d: &str, _s: &str) -> Result<QueryResult> {
        Ok(QueryResult {
            rows_affected: 3,
            ..Default::default()
        })
    }
    async fn apply_edits(&self, _d: &str, _t: &str, _e: &[CellEdit]) -> Result<u64> {
        Ok(0)
    }
    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

struct Provider;

#[async_trait]
impl DriverProvider for Provider {
    async fn driver(&self, _id: &str) -> Result<Arc<dyn DriverAdapter>> {
        Ok(Arc::new(Mock))
    }
    fn is_connected(&self, id: &str) -> bool {
        matches!(id, "c1" | "c2" | "c3")
    }
}

struct H {
    _dir: tempfile::TempDir,
    handle: BridgeHandle,
    events: UnboundedReceiver<UiEvent>,
    approvals: ApprovalManager,
    path: PathBuf,
    token: String,
}

async fn harness(ttl: Duration) -> H {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("manta.sock");
    let approvals = ApprovalManager::new(ttl);
    let (handle, events) = BridgeServer::start(
        BridgeConfig::new(path.clone()),
        Arc::new(Provider),
        approvals.clone(),
    )
    .await
    .unwrap();
    let token = handle.issue_token(SessionScope {
        connection_id: "c1".into(),
        connection_name: "local".into(),
        engine: EngineKind::Postgres,
        env_tag: EnvTag::Local,
        database: "db".into(),
        access_mode: AccessMode::ApprovalRequired,
        agent_session_id: "s1".into(),
        agent_name: "claude".into(),
        agent_query_timeout_secs: 30,
    });
    H {
        _dir: dir,
        handle,
        events,
        approvals,
        path,
        token,
    }
}

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

async fn cli(h: &H, args: &[&str], wait_secs: Option<&str>) -> Out {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_manta"));
    cmd.args(args)
        .env_clear()
        .env("MANTA_SOCKET", &h.path)
        .env("MANTA_TOKEN", &h.token);
    if let Some(w) = wait_secs {
        cmd.env("MANTA_WAIT_SECS", w);
    }
    let o = tokio::task::spawn_blocking(move || cmd.output().unwrap())
        .await
        .unwrap();
    Out {
        code: o.status.code().unwrap(),
        stdout: String::from_utf8(o.stdout).unwrap(),
        stderr: String::from_utf8(o.stderr).unwrap(),
    }
}

fn json_of(o: &Out) -> Json {
    serde_json::from_str(&o.stdout).unwrap_or_else(|e| panic!("bad json {e}: {}", o.stdout))
}

/// Starts a mutate that nobody decides within 1 s and returns its approval id.
async fn pending_mutate(h: &H) -> String {
    let o = cli(
        h,
        &["mutate", "UPDATE users SET a = 1", "--reason", "r"],
        Some("1"),
    )
    .await;
    assert_eq!(o.code, 3, "stderr: {}", o.stderr);
    let id = o
        .stdout
        .split("manta wait ")
        .nth(1)
        .expect("wait hint on stdout")
        .trim()
        .to_string();
    assert!(!id.is_empty());
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn status_schema_query_json() {
    let h = harness(Duration::from_secs(60)).await;
    let s = cli(&h, &["status", "--json"], None).await;
    assert_eq!(s.code, 0, "{}", s.stderr);
    assert_eq!(json_of(&s)["database"], "db");

    let s = cli(&h, &["schema", "--json"], None).await;
    assert_eq!(s.code, 0, "{}", s.stderr);
    assert_eq!(json_of(&s)["database"], "db");

    let q = cli(&h, &["query", "SELECT 1", "--json"], None).await;
    assert_eq!(q.code, 0, "{}", q.stderr);
    assert_eq!(json_of(&q)["rows"], json!([[{"Int": 1}]]));
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn human_output_is_readable() {
    let h = harness(Duration::from_secs(60)).await;
    let s = cli(&h, &["status"], None).await;
    assert_eq!(s.code, 0);
    assert!(s.stdout.contains("database: db"), "{}", s.stdout);
    let q = cli(&h, &["query", "SELECT 1"], None).await;
    assert_eq!(q.code, 0);
    assert!(q.stdout.starts_with("n\n-\n1\n"), "{}", q.stdout);
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn query_of_write_is_refused_with_mutate_hint() {
    let h = harness(Duration::from_secs(60)).await;
    let o = cli(&h, &["query", "DELETE FROM users"], None).await;
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("manta mutate"), "{}", o.stderr);
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mutate_pending_then_approve_then_wait() {
    let h = harness(Duration::from_secs(60)).await;
    let id = pending_mutate(&h).await;
    h.approvals
        .decide(&id, ApprovalDecision::Approve)
        .await
        .unwrap();
    let w = cli(&h, &["wait", &id], Some("5")).await;
    assert_eq!(w.code, 0, "{}", w.stderr);
    assert!(w.stdout.contains("executed"), "{}", w.stdout);
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mutate_rejected_prints_note() {
    let h = harness(Duration::from_secs(60)).await;
    let id = pending_mutate(&h).await;
    h.approvals
        .decide(
            &id,
            ApprovalDecision::Reject {
                note: Some("too risky".into()),
            },
        )
        .await
        .unwrap();
    let w = cli(&h, &["wait", &id], Some("5")).await;
    assert_eq!(w.code, 2);
    assert!(w.stderr.contains("too risky"), "{}", w.stderr);
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mutate_expired_exits_4() {
    let h = harness(Duration::from_secs(1)).await;
    let o = cli(
        &h,
        &["mutate", "UPDATE users SET a = 1", "--reason", "r"],
        Some("5"),
    )
    .await;
    assert_eq!(o.code, 4, "stdout {} stderr {}", o.stdout, o.stderr);
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn open_emits_ui_event() {
    let mut h = harness(Duration::from_secs(60)).await;
    let o = cli(&h, &["open", "orders"], None).await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    match h.events.recv().await.unwrap() {
        UiEvent::OpenObjectTab { object, .. } => assert_eq!(object, "orders"),
        other => panic!("unexpected event {other:?}"),
    }
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_token_and_bad_wait_secs_exit_1() {
    let mut h = harness(Duration::from_secs(60)).await;
    let bad = cli(
        &h,
        &["mutate", "UPDATE t SET a=1", "--reason", "r"],
        Some("abc"),
    )
    .await;
    assert_eq!(bad.code, 1);
    assert!(bad.stderr.contains("MANTA_WAIT_SECS"), "{}", bad.stderr);
    h.token = "wrong".into();
    let o = cli(&h, &["status"], None).await;
    assert_eq!(o.code, 1);
    assert!(!o.stderr.is_empty());
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn extra_positionals_exit_1_without_sending() {
    let mut h = harness(Duration::from_secs(60)).await;
    for args in [
        &[
            "mutate",
            "DELETE FROM orders",
            "WHERE",
            "id=5",
            "--reason",
            "x",
        ][..],
        &["query", "SELECT", "1"][..],
        &["wait", "a", "b"][..],
        &["open", "orders", "extra"][..],
        &["schema", "a", "b"][..],
        &["status", "x"][..],
    ] {
        let o = cli(&h, args, None).await;
        assert_eq!(
            o.code, 1,
            "{args:?}: stdout {} stderr {}",
            o.stdout, o.stderr
        );
        assert!(
            o.stderr.contains("unexpected argument"),
            "{args:?}: {}",
            o.stderr
        );
        assert!(o.stdout.is_empty(), "{args:?}: {}", o.stdout);
    }
    assert!(
        h.approvals.all_pending().await.is_empty(),
        "no approval may be created"
    );
    assert!(h.events.try_recv().is_err(), "no UI event may be emitted");
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn json_pending_keeps_stdout_pure_and_hints_on_stderr() {
    let h = harness(Duration::from_secs(60)).await;
    let o = cli(
        &h,
        &[
            "mutate",
            "UPDATE users SET a = 1",
            "--reason",
            "r",
            "--json",
        ],
        Some("1"),
    )
    .await;
    assert_eq!(o.code, 3, "stderr: {}", o.stderr);
    let v = json_of(&o);
    let id = v["approval_id"].as_str().expect("approval_id in json");
    assert!(
        o.stderr.contains(&format!("manta wait {id}")),
        "{}",
        o.stderr
    );
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_status_reports_and_exits_zero() {
    let mut h = harness(Duration::from_secs(60)).await;
    let o = cli(&h, &["agent-status", "needs-you"], None).await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    match h.events.recv().await.unwrap() {
        UiEvent::AgentStatus { status, .. } => {
            assert_eq!(status, manta_core::ipc::ReportedStatus::NeedsYou)
        }
        other => panic!("unexpected event {other:?}"),
    }
    h.handle.shutdown().await;
}

#[test]
fn agent_status_exits_zero_without_bridge() {
    let start = std::time::Instant::now();
    let o = Command::new(env!("CARGO_BIN_EXE_manta"))
        .args(["agent-status", "working"])
        .env_clear()
        .env("MANTA_SOCKET", "/nonexistent/manta.sock")
        .env("MANTA_TOKEN", "t")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[cfg(unix)]
#[test]
fn agent_status_then_runs_user_command_with_payload() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("out");
    let payload = r#"{"type":"agent-turn-complete"}"#;
    let o = Command::new(env!("CARGO_BIN_EXE_manta"))
        .args(["agent-status", "idle", "--then", "sh", "-c"])
        .arg(format!("printf %s \"$0\" > {}", file.display()))
        .arg(payload)
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), payload);
}

fn conn_info(id: &str, name: &str) -> WorkspaceConnectionInfo {
    WorkspaceConnectionInfo {
        id: id.into(),
        name: name.into(),
        engine: EngineKind::Postgres,
        env_tag: EnvTag::Local,
        access_mode: AccessMode::ApprovalRequired,
        default_database: Some("main".into()),
        agent_query_timeout_secs: 30,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_query_passes_connection_flags() {
    let h = harness(Duration::from_secs(60)).await;
    h.handle
        .set_workspace_connections(vec![conn_info("c1", "local"), conn_info("c2", "other")]);
    let off = cli(
        &h,
        &[
            "query",
            "SELECT 1",
            "--connection",
            "c2",
            "--database",
            "d2",
        ],
        None,
    )
    .await;
    assert_eq!(off.code, 1);
    assert!(off.stderr.contains("cannot override"), "{}", off.stderr);

    h.handle.set_agent_cross_connection(true);
    let q = cli(
        &h,
        &[
            "query",
            "SELECT 1",
            "--connection",
            "c2",
            "--database",
            "d2",
        ],
        None,
    )
    .await;
    assert_eq!(q.code, 0, "{}", q.stderr);
    let s = cli(
        &h,
        &[
            "schema",
            "--connection",
            "other",
            "--database",
            "d2",
            "--json",
        ],
        None,
    )
    .await;
    assert_eq!(s.code, 0, "{}", s.stderr);
    assert_eq!(json_of(&s)["database"], "d2");
    h.handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_connections_lists_allowed_open() {
    let h = harness(Duration::from_secs(60)).await;
    h.handle.set_workspace_connections(vec![
        conn_info("c1", "local"),
        conn_info("c2", "other"),
        conn_info("c3", "secret"),
    ]);
    h.handle
        .set_mcp_config(false, None, ["c3".to_string()].into_iter().collect());
    h.handle.set_agent_cross_connection(true);
    let o = cli(&h, &["connections"], None).await;
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(o.stdout.contains("local\tPostgres\tc1"), "{}", o.stdout);
    assert!(o.stdout.contains("other\tPostgres\tc2"), "{}", o.stdout);
    assert!(!o.stdout.contains("secret"), "{}", o.stdout);
    h.handle.shutdown().await;
}
