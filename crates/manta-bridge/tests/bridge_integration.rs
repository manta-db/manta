#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use manta_bridge::{BridgeConfig, BridgeHandle, BridgeServer, SessionScope, generate_token};
use manta_core::approval::{ApprovalDecision, ApprovalManager, ApprovalState};
use manta_core::connection::{AccessMode, EngineKind, EnvTag, WorktreeKey};
use manta_core::driver::{
    CellEdit, DriverAdapter, DriverCapabilities, DriverProvider, ObjectSchema, PageRequest,
    QueryResult, RoutineDefinition, RoutineInfo, RoutineKind, SchemaSummary,
};
use manta_core::ipc::{
    BridgeCapabilities, BridgeMethod, BridgeRequest, BridgeResponse, MutateOutcome, ReportedStatus,
    UiEvent, WorkspaceConnectionInfo,
};
use manta_core::{MantaError, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::sync::mpsc::UnboundedReceiver;

// ---------- mocks ----------

#[derive(Default)]
struct Mock {
    reads: AtomicUsize,
    writes: AtomicUsize,
    fail_write: bool,
    block_reads: bool,
    read_started: tokio::sync::Notify,
    read_gate: tokio::sync::Notify,
    block_writes: bool,
    write_started: tokio::sync::Notify,
    write_gate: tokio::sync::Notify,
    with_table: bool,
    with_routine: bool,
    fail_list_routines: bool,
    fail_get_schema: bool,
    reads_dropped: AtomicUsize,
}

/// Counts a blocked read whose future was dropped before it returned.
struct DropCount<'a>(Option<&'a AtomicUsize>);

impl Drop for DropCount<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.0 {
            c.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[async_trait]
impl DriverAdapter for Mock {
    fn engine(&self) -> EngineKind {
        EngineKind::Postgres
    }
    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities::default()
    }
    async fn list_databases(&self) -> Result<Vec<String>> {
        Ok(vec!["app".into(), "analytics".into()])
    }
    async fn get_schema(&self, database: &str, object: Option<&str>) -> Result<SchemaSummary> {
        if self.fail_get_schema {
            return Err(MantaError::Driver("connection reset".into()));
        }
        if let Some(o) = object {
            return Err(MantaError::Driver(format!("object not found: {o}")));
        }
        let objects = if self.with_table {
            vec![ObjectSchema {
                name: "t".into(),
                schema: None,
                kind: "table".into(),
                columns: vec![],
                indexes: vec![],
                foreign_keys: vec![],
            }]
        } else {
            vec![]
        };
        Ok(SchemaSummary {
            database: database.to_string(),
            objects,
        })
    }
    async fn list_routines(&self, _database: &str) -> Result<Vec<RoutineInfo>> {
        if self.fail_list_routines {
            return Err(MantaError::Driver("no routines".into()));
        }
        Ok(if self.with_routine {
            vec![RoutineInfo {
                kind: RoutineKind::Function,
                schema: None,
                name: "calc".into(),
                signature: None,
                table: None,
            }]
        } else {
            vec![]
        })
    }
    async fn routine_definition(
        &self,
        _database: &str,
        _routine: &RoutineInfo,
    ) -> Result<Option<RoutineDefinition>> {
        Ok(Some(RoutineDefinition {
            ddl: Some("CREATE FUNCTION calc() ...".into()),
            properties: vec![],
        }))
    }
    async fn fetch_page(&self, _d: &str, _r: PageRequest) -> Result<QueryResult> {
        Ok(QueryResult::default())
    }
    async fn execute_read(&self, _d: &str, _q: &str, _l: Option<usize>) -> Result<QueryResult> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.block_reads {
            let mut dropped = DropCount(Some(&self.reads_dropped));
            self.read_started.notify_one();
            self.read_gate.notified().await;
            dropped.0 = None;
        }
        Ok(QueryResult {
            execution_time_ms: 7,
            ..Default::default()
        })
    }
    async fn execute_write(&self, _d: &str, _s: &str) -> Result<QueryResult> {
        if self.block_writes {
            self.write_started.notify_one();
            self.write_gate.notified().await;
        }
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.fail_write {
            return Err(MantaError::Driver("boom".into()));
        }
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

struct Provider(Arc<Mock>);

#[async_trait]
impl DriverProvider for Provider {
    async fn driver(&self, _id: &str) -> Result<Arc<dyn DriverAdapter>> {
        Ok(self.0.clone())
    }
}

// ---------- harness ----------

struct H {
    _dir: tempfile::TempDir,
    handle: BridgeHandle,
    events: UnboundedReceiver<UiEvent>,
    approvals: ApprovalManager,
    mock: Arc<Mock>,
    path: PathBuf,
}

async fn harness_with(fail_write: bool, max_wait: Duration) -> H {
    harness_mock(
        Mock {
            fail_write,
            ..Default::default()
        },
        max_wait,
    )
    .await
}

async fn harness_mock(mock: Mock, max_wait: Duration) -> H {
    let mock = Arc::new(mock);
    harness_provider(mock.clone(), Arc::new(Provider(mock)), max_wait).await
}

async fn harness_provider(
    mock: Arc<Mock>,
    provider: Arc<dyn DriverProvider>,
    max_wait: Duration,
) -> H {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("manta.sock");
    let approvals = ApprovalManager::new(Duration::from_secs(60));
    let (handle, events) = BridgeServer::start(
        BridgeConfig {
            socket_path: path.clone(),
            default_wait: Duration::from_secs(5),
            max_wait,
        },
        provider,
        approvals.clone(),
    )
    .await
    .unwrap();
    H {
        _dir: dir,
        handle,
        events,
        approvals,
        mock,
        path,
    }
}

async fn harness() -> H {
    harness_with(false, Duration::from_secs(30)).await
}

fn scope(session: &str, access: AccessMode) -> SessionScope {
    SessionScope {
        connection_id: "c1".into(),
        connection_name: "local".into(),
        engine: EngineKind::Postgres,
        env_tag: EnvTag::Local,
        database: "db".into(),
        access_mode: access,
        agent_session_id: session.into(),
        agent_name: "claude".into(),
        agent_query_timeout_secs: 30,
    }
}

fn scope_with_timeout(session: &str, access: AccessMode, secs: u32) -> SessionScope {
    SessionScope {
        agent_query_timeout_secs: secs,
        ..scope(session, access)
    }
}

fn blocking_reads() -> Mock {
    Mock {
        block_reads: true,
        ..Default::default()
    }
}

fn select_one() -> BridgeMethod {
    BridgeMethod::Query {
        query: "SELECT 1".into(),
        limit: None,
        open_tab: false,
        connection: None,
        database: None,
    }
}

fn timeout_message(secs: u32) -> String {
    format!(
        "query timed out after {secs}s (agent query timeout for connection \"local\"; change it in the connection settings)"
    )
}

#[tokio::test]
async fn query_times_out_and_drops_the_read() {
    let h = harness_mock(blocking_reads(), Duration::from_secs(30)).await;
    let t = h
        .handle
        .issue_token(scope_with_timeout("s1", AccessMode::ReadOnly, 1));
    let r = call(&h, &t, select_one()).await;
    assert_eq!(code(&r), "query_timeout");
    assert_eq!(r.error.as_ref().unwrap().message, timeout_message(1));
    eventually(|| async { h.mock.reads_dropped.load(Ordering::SeqCst) == 1 }).await;
}

#[tokio::test]
async fn zero_timeout_means_no_limit() {
    let h = harness_mock(blocking_reads(), Duration::from_secs(30)).await;
    let t = h
        .handle
        .issue_token(scope_with_timeout("s1", AccessMode::ReadOnly, 0));
    let mut c = Client::connect(&h.path).await;
    c.send(&t, select_one()).await;
    h.mock.read_started.notified().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    h.mock.read_gate.notify_one();
    let r = tokio::time::timeout(Duration::from_secs(5), c.recv())
        .await
        .unwrap();
    assert!(r.ok, "{r:?}");
    assert_eq!(h.mock.reads_dropped.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mutate_preview_times_out() {
    let h = harness_mock(blocking_reads(), Duration::from_secs(30)).await;
    let t = h
        .handle
        .issue_token(scope_with_timeout("s1", AccessMode::ApprovalRequired, 1));
    let r = call(
        &h,
        &t,
        mutate("DELETE FROM x", Some("SELECT * FROM x"), None),
    )
    .await;
    assert_eq!(code(&r), "query_timeout");
    assert_eq!(r.error.as_ref().unwrap().message, timeout_message(1));
    assert!(h.approvals.all_pending().await.is_empty());
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn update_connection_changes_timeout_for_live_session() {
    let h = harness_mock(blocking_reads(), Duration::from_secs(30)).await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    h.handle.update_connection(
        "c1",
        "local",
        EnvTag::Local,
        AccessMode::ApprovalRequired,
        1,
    );
    let r = call(&h, &t, select_one()).await;
    assert_eq!(code(&r), "query_timeout");
    assert_eq!(r.error.as_ref().unwrap().message, timeout_message(1));
}

#[tokio::test]
async fn auto_approved_write_is_not_timed_out() {
    let h = harness_mock(blocking_writes(), Duration::from_secs(30)).await;
    let t = h
        .handle
        .issue_token(scope_with_timeout("s1", AccessMode::AutoApprove, 1));
    let mut c = Client::connect(&h.path).await;
    c.send(&t, mutate("DELETE FROM x", None, None)).await;
    h.mock.write_started.notified().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    h.mock.write_gate.notify_one();
    let r = tokio::time::timeout(Duration::from_secs(5), c.recv())
        .await
        .unwrap();
    assert!(
        matches!(outcome(&r).state, ApprovalState::Executed { .. }),
        "{r:?}"
    );
}

struct Client {
    r: BufReader<ReadHalf<manta_bridge::BridgeStream>>,
    w: WriteHalf<manta_bridge::BridgeStream>,
}

impl Client {
    async fn connect(path: &std::path::Path) -> Self {
        let stream = manta_bridge::connect(path).await.unwrap();
        let (r, w) = tokio::io::split(stream);
        Self {
            r: BufReader::new(r),
            w,
        }
    }
    async fn send(&mut self, token: &str, method: BridgeMethod) {
        self.send_named(token, None, method).await;
    }
    async fn send_named(
        &mut self,
        token: &str,
        client_name: Option<String>,
        method: BridgeMethod,
    ) {
        let req = BridgeRequest {
            id: "r1".into(),
            token: token.into(),
            client_name,
            method,
        };
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        self.w.write_all(line.as_bytes()).await.unwrap();
    }
    async fn recv(&mut self) -> BridgeResponse {
        let mut line = String::new();
        self.r.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }
    async fn call(&mut self, token: &str, method: BridgeMethod) -> BridgeResponse {
        self.send(token, method).await;
        tokio::time::timeout(Duration::from_secs(10), self.recv())
            .await
            .expect("response timed out")
    }
}

async fn call(h: &H, token: &str, method: BridgeMethod) -> BridgeResponse {
    Client::connect(&h.path).await.call(token, method).await
}

fn code(r: &BridgeResponse) -> &str {
    assert!(!r.ok, "expected error, got {r:?}");
    &r.error.as_ref().unwrap().code
}

fn outcome(r: &BridgeResponse) -> MutateOutcome {
    assert!(r.ok, "expected ok, got {r:?}");
    serde_json::from_value(r.data.clone().unwrap()).unwrap()
}

fn mutate(stmt: &str, preview: Option<&str>, wait: Option<u64>) -> BridgeMethod {
    BridgeMethod::Mutate {
        statement: stmt.into(),
        reason: "because".into(),
        preview: preview.map(String::from),
        wait_secs: wait,
        connection: None,
        database: None,
    }
}

async fn eventually<F, Fut>(mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..300 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not met within 3s");
}

async fn wait_pending(a: &ApprovalManager) -> String {
    for _ in 0..300 {
        if let Some(r) = a.all_pending().await.first() {
            return r.request.id.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no pending approval within 3s");
}

async fn next_audit(rx: &mut UnboundedReceiver<UiEvent>) -> (String, String) {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("no event")
            .expect("closed");
        if let UiEvent::AuditLogged {
            statement, outcome, ..
        } = ev
        {
            return (statement, outcome);
        }
    }
}

fn no_driver_calls(h: &H) {
    assert_eq!(h.mock.reads.load(Ordering::SeqCst), 0);
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

// ---------- tests ----------

#[tokio::test]
async fn rejects_missing_forged_and_revoked_token() {
    let h = harness().await;
    let q = || BridgeMethod::Query {
        query: "SELECT 1".into(),
        limit: None,
        open_tab: false,
        connection: None,
        database: None,
    };
    assert_eq!(code(&call(&h, "", q()).await), "auth");
    assert_eq!(code(&call(&h, "forged", q()).await), "auth");
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    h.handle.revoke_token(&t).await;
    assert_eq!(code(&call(&h, &t, q()).await), "auth");
    assert_eq!(code(&call(&h, &t, BridgeMethod::Status).await), "auth");
    no_driver_calls(&h);
}

#[tokio::test]
async fn tokens_are_64_hex_chars_and_unique() {
    let h = harness().await;
    let a = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let b = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    assert_eq!(a.len(), 64);
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a, b);
}

#[tokio::test]
async fn stale_socket_removed_and_permissions_0600() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("manta.sock");
    std::fs::write(&path, b"stale").unwrap();
    let approvals = ApprovalManager::default();
    let (handle, _rx) = BridgeServer::start(
        BridgeConfig {
            socket_path: path.clone(),
            default_wait: Duration::from_secs(1),
            max_wait: Duration::from_secs(2),
        },
        Arc::new(Provider(Arc::new(Mock::default()))),
        approvals.clone(),
    )
    .await
    .unwrap();
    #[cfg(unix)]
    {
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // A second server on a live socket must refuse to start.
    let second = BridgeServer::start(
        BridgeConfig {
            socket_path: path.clone(),
            default_wait: Duration::from_secs(1),
            max_wait: Duration::from_secs(2),
        },
        Arc::new(Provider(Arc::new(Mock::default()))),
        approvals,
    )
    .await;
    assert!(matches!(second, Err(MantaError::Connection(_))));
    handle.shutdown().await;
    #[cfg(unix)]
    assert!(!path.exists());
}

#[tokio::test]
async fn status_reports_scope() {
    let h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(&h, &t, BridgeMethod::Status).await;
    assert!(r.ok);
    let d = r.data.unwrap();
    assert_eq!(d["connection_name"], "local");
    assert_eq!(d["database"], "db");
}

#[tokio::test]
async fn query_read_returns_rows_and_emits_open_tab() {
    let mut h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(
        &h,
        &t,
        BridgeMethod::Query {
            query: "SELECT 1".into(),
            limit: Some(10),
            open_tab: true,
            connection: None,
            database: None,
        },
    )
    .await;
    assert!(r.ok, "{r:?}");
    let res: QueryResult = serde_json::from_value(r.data.unwrap()).unwrap();
    assert_eq!(res.execution_time_ms, 7);
    assert_eq!(h.mock.reads.load(Ordering::SeqCst), 1);
    match h.events.recv().await.unwrap() {
        UiEvent::OpenQueryResultTab {
            worktree,
            agent_session_id,
            ..
        } => {
            assert_eq!(worktree, WorktreeKey::new("c1", "db"));
            assert_eq!(agent_session_id, Some("s1".into()));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn launch_needs_no_token_and_hands_args_to_the_ui() {
    let mut h = harness().await;
    let args = vec!["C:\\data\\shop.db".to_string()];
    let r = call(&h, "", BridgeMethod::Launch { args: args.clone() }).await;
    assert!(r.ok, "{r:?}");
    match h.events.recv().await.unwrap() {
        UiEvent::Launch { args: got } => assert_eq!(got, args),
        other => panic!("unexpected {other:?}"),
    }
    no_driver_calls(&h);
}

#[tokio::test]
async fn agent_status_emits_ui_event_for_agent_token() {
    let mut h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(
        &h,
        &t,
        BridgeMethod::AgentStatus {
            status: ReportedStatus::Working,
            provider_session_id: Some("t1".into()),
        },
    )
    .await;
    assert!(r.ok, "{r:?}");
    assert!(r.data.is_none());
    match h.events.recv().await.unwrap() {
        UiEvent::AgentStatus {
            worktree,
            agent_session_id,
            status,
            provider_session_id,
        } => {
            assert_eq!(worktree, WorktreeKey::new("c1", "db"));
            assert_eq!(agent_session_id, "s1");
            assert_eq!(provider_session_id.as_deref(), Some("t1"));
            assert_eq!(status, ReportedStatus::Working);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn agent_status_rejects_workspace_token() {
    let mut h = harness().await;
    let ws_token = generate_token();
    h.handle
        .set_mcp_config(true, Some(ws_token.clone()), Default::default());
    let r = call(
        &h,
        &ws_token,
        BridgeMethod::AgentStatus {
            status: ReportedStatus::Idle,
            provider_session_id: None,
        },
    )
    .await;
    assert!(!r.ok);
    assert_eq!(code(&r), "auth");
    assert!(
        r.error
            .unwrap()
            .message
            .ends_with("agent-status needs an agent session token")
    );
    assert!(h.events.try_recv().is_err());
}

#[tokio::test]
async fn open_emits_agent_session() {
    let mut h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(
        &h,
        &t,
        BridgeMethod::Open {
            target: "users".into(),
            connection: None,
            database: None,
        },
    )
    .await;
    assert!(r.ok, "{r:?}");
    match h.events.recv().await.unwrap() {
        UiEvent::OpenObjectTab {
            agent_session_id, ..
        } => assert_eq!(agent_session_id, Some("s1".into())),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn workspace_query_open_tab_carries_no_agent_session() {
    let mut h = harness().await;
    let ws_token = generate_token();
    h.handle.set_workspace_connections(vec![ws_conn(
        "c1",
        "Main DB",
        EngineKind::Postgres,
        AccessMode::ApprovalRequired,
        Some("app"),
    )]);
    h.handle
        .set_mcp_config(true, Some(ws_token.clone()), Default::default());
    let r = call(
        &h,
        &ws_token,
        BridgeMethod::Query {
            query: "SELECT 1".into(),
            limit: Some(10),
            open_tab: true,
            connection: Some("Main DB".into()),
            database: Some("app".into()),
        },
    )
    .await;
    assert!(r.ok, "{r:?}");
    match h.events.recv().await.unwrap() {
        UiEvent::OpenQueryResultTab {
            agent_session_id, ..
        } => assert_eq!(agent_session_id, None),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn query_rejects_write_and_session_switch() {
    let h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::AutoApprove));
    let q = |s: &str| BridgeMethod::Query {
        query: s.into(),
        limit: None,
        open_tab: false,
        connection: None,
        database: None,
    };
    assert_eq!(
        code(&call(&h, &t, q("DELETE FROM users")).await),
        "query_rejected"
    );
    assert_eq!(
        code(&call(&h, &t, q("USE other_db")).await),
        "session_switch_blocked"
    );
    no_driver_calls(&h);
}

#[tokio::test]
async fn mutate_session_switch_blocked_even_on_auto_approve() {
    let h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::AutoApprove));
    let r = call(&h, &t, mutate("USE other_db", None, None)).await;
    assert_eq!(code(&r), "session_switch_blocked");
    no_driver_calls(&h);
}

#[tokio::test]
async fn mutate_read_only_blocked() {
    let h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(&h, &t, mutate("DELETE FROM x", None, None)).await;
    assert_eq!(code(&r), "read_only_blocked");
    no_driver_calls(&h);
}

#[tokio::test]
async fn mutate_preview_must_be_read() {
    let h = harness().await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let r = call(
        &h,
        &t,
        mutate("UPDATE x SET a=1", Some("DELETE FROM x"), Some(1)),
    )
    .await;
    assert_eq!(code(&r), "query_rejected");
    assert!(h.approvals.all_pending().await.is_empty());
    no_driver_calls(&h);
}

#[tokio::test]
async fn mutate_auto_approve_executes_and_audits() {
    let mut h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::AutoApprove));
    let r = call(&h, &t, mutate("DELETE FROM x", None, None)).await;
    let o = outcome(&r);
    assert!(o.approval_id.is_none());
    match o.state {
        ApprovalState::Executed { result } => assert_eq!(result.rows_affected, 3),
        s => panic!("unexpected {s:?}"),
    }
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 1);
    let (stmt, _) = next_audit(&mut h.events).await;
    assert_eq!(stmt, "DELETE FROM x");
}

#[tokio::test]
async fn mutate_approved_within_wait_returns_executed() {
    let h = harness().await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let a = h.approvals.clone();
    let decider = tokio::spawn(async move {
        let id = wait_pending(&a).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        a.decide(&id, ApprovalDecision::Approve).await.unwrap();
        id
    });
    let r = call(&h, &t, mutate("DELETE FROM x", Some("SELECT 1"), Some(5))).await;
    let id = decider.await.unwrap();
    let o = outcome(&r);
    assert_eq!(o.approval_id.as_deref(), Some(id.as_str()));
    match o.state {
        ApprovalState::Executed { result } => assert_eq!(result.rows_affected, 3),
        s => panic!("unexpected {s:?}"),
    }
    let rec = h.approvals.get(&id).await.unwrap();
    assert_eq!(rec.request.preview.unwrap().result.execution_time_ms, 7);
}

#[tokio::test]
async fn mutate_times_out_pending_then_wait_returns_executed() {
    let h = harness().await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let r = call(&h, &t, mutate("DELETE FROM x", None, Some(1))).await;
    let o = outcome(&r);
    assert_eq!(o.state, ApprovalState::Pending);
    let id = o.approval_id.unwrap();
    h.approvals
        .decide(&id, ApprovalDecision::Approve)
        .await
        .unwrap();
    let r = call(
        &h,
        &t,
        BridgeMethod::Wait {
            approval_id: id,
            wait_secs: Some(5),
        },
    )
    .await;
    assert!(matches!(outcome(&r).state, ApprovalState::Executed { .. }));
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn client_disconnect_does_not_cancel() {
    let h = harness().await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let mut c = Client::connect(&h.path).await;
    c.send(&t, mutate("DELETE FROM x", None, Some(30))).await;
    let id = wait_pending(&h.approvals).await;
    eventually(|| async { h.approvals.get(&id).await.unwrap().active_waiters == 1 }).await;
    drop(c);
    eventually(|| async { h.approvals.get(&id).await.unwrap().active_waiters == 0 }).await;
    assert_eq!(
        h.approvals.get(&id).await.unwrap().state,
        ApprovalState::Pending
    );
    h.approvals
        .decide(&id, ApprovalDecision::Approve)
        .await
        .unwrap();
    let r = call(
        &h,
        &t,
        BridgeMethod::Wait {
            approval_id: id,
            wait_secs: Some(5),
        },
    )
    .await;
    assert!(matches!(outcome(&r).state, ApprovalState::Executed { .. }));
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn wait_on_other_sessions_approval_is_not_found() {
    let h = harness().await;
    let a = h
        .handle
        .issue_token(scope("sA", AccessMode::ApprovalRequired));
    let b = h
        .handle
        .issue_token(scope("sB", AccessMode::ApprovalRequired));
    let id = outcome(&call(&h, &a, mutate("DELETE FROM x", None, Some(1))).await)
        .approval_id
        .unwrap();
    let wait = |id: String| BridgeMethod::Wait {
        approval_id: id,
        wait_secs: Some(1),
    };
    let other = call(&h, &b, wait(id)).await;
    let random = call(&h, &b, wait("nope".into())).await;
    assert_eq!(code(&other), "approval_not_found");
    assert_eq!(code(&random), "approval_not_found");
    assert_eq!(
        other.error.unwrap().message.replace("nope", ""),
        random.error.unwrap().message.replace("nope", "")
    );
}

#[tokio::test]
async fn revoke_token_cancels_pending() {
    let h = harness().await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let id = outcome(&call(&h, &t, mutate("DELETE FROM x", None, Some(1))).await)
        .approval_id
        .unwrap();
    let mut c = Client::connect(&h.path).await;
    c.send(
        &t,
        BridgeMethod::Wait {
            approval_id: id.clone(),
            wait_secs: Some(30),
        },
    )
    .await;
    eventually(|| async { h.approvals.get(&id).await.unwrap().active_waiters == 1 }).await;
    h.handle.revoke_token(&t).await;
    let r = tokio::time::timeout(Duration::from_secs(5), c.recv())
        .await
        .unwrap();
    assert_eq!(outcome(&r).state, ApprovalState::Cancelled);
    assert!(h.approvals.get(&id).await.is_none());
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn wait_secs_clamped() {
    let h = harness_with(false, Duration::from_secs(1)).await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let start = std::time::Instant::now();
    let r = call(&h, &t, mutate("DELETE FROM x", None, Some(100_000))).await;
    assert_eq!(outcome(&r).state, ApprovalState::Pending);
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn executor_failure_reports_failed() {
    let h = harness_with(true, Duration::from_secs(30)).await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let a = h.approvals.clone();
    tokio::spawn(async move {
        let id = wait_pending(&a).await;
        a.decide(&id, ApprovalDecision::Approve).await.unwrap();
    });
    let r = call(&h, &t, mutate("DELETE FROM x", None, Some(5))).await;
    match outcome(&r).state {
        ApprovalState::Failed { error } => assert!(error.contains("boom")),
        s => panic!("unexpected {s:?}"),
    }
}

#[tokio::test]
async fn malformed_json_is_bad_request() {
    let h = harness().await;
    let mut c = Client::connect(&h.path).await;
    c.w.write_all(b"not json\n").await.unwrap();
    let r = c.recv().await;
    assert_eq!(code(&r), "bad_request");
}

#[tokio::test]
async fn revoke_during_mutate_leaves_no_live_approval() {
    let h = harness_mock(
        Mock {
            block_reads: true,
            ..Default::default()
        },
        Duration::from_secs(30),
    )
    .await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let mut c = Client::connect(&h.path).await;
    c.send(&t, mutate("DELETE FROM x", Some("SELECT 1"), Some(5)))
        .await;
    // Request is now parked inside the preview read, before submit.
    h.mock.read_started.notified().await;
    h.handle.revoke_token(&t).await;
    h.mock.read_gate.notify_one();
    let r = tokio::time::timeout(Duration::from_secs(5), c.recv())
        .await
        .unwrap();
    assert_eq!(code(&r), "auth");
    assert!(h.approvals.all_pending().await.is_empty());
    assert!(h.approvals.records_for_session("s1").await.is_empty());
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn edited_statement_is_policy_checked() {
    let h = harness().await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let a = h.approvals.clone();
    tokio::spawn(async move {
        let id = wait_pending(&a).await;
        a.decide(
            &id,
            ApprovalDecision::EditAndApprove {
                statement: "USE other_db".into(),
            },
        )
        .await
        .unwrap();
    });
    let r = call(&h, &t, mutate("DELETE FROM x", None, Some(5))).await;
    match outcome(&r).state {
        ApprovalState::Failed { error } => assert!(error.contains("session switch")),
        s => panic!("unexpected {s:?}"),
    }
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

/// Fails every driver lookup the way an SSH tunnel with an untrusted host key does.
struct HostKeyProvider {
    mismatch: bool,
}

#[async_trait]
impl DriverProvider for HostKeyProvider {
    async fn driver(&self, _id: &str) -> Result<Arc<dyn DriverAdapter>> {
        Err(if self.mismatch {
            MantaError::SshHostKeyMismatch {
                host: "bastion".into(),
                port: 22,
                fingerprint: "SHA256:abc".into(),
            }
        } else {
            MantaError::SshHostKeyUnknown {
                host: "bastion".into(),
                port: 22,
                fingerprint: "SHA256:abc".into(),
                public_key_openssh: "ssh-ed25519 AAAA".into(),
            }
        })
    }
}

#[tokio::test]
async fn ssh_host_key_errors_have_distinct_codes() {
    for (mismatch, expected) in [
        (false, "ssh_host_key_unknown"),
        (true, "ssh_host_key_mismatch"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("manta.sock");
        let (handle, _events) = BridgeServer::start(
            BridgeConfig::new(path.clone()),
            Arc::new(HostKeyProvider { mismatch }),
            ApprovalManager::new(Duration::from_secs(60)),
        )
        .await
        .unwrap();
        let token = handle.issue_token(scope("s1", AccessMode::ApprovalRequired));
        let resp = Client::connect(&path)
            .await
            .call(
                &token,
                BridgeMethod::Schema {
                    object: None,
                    connection: None,
                    database: None,
                },
            )
            .await;
        assert_eq!(code(&resp), expected);
        handle.shutdown().await;
    }
}

fn blocking_writes() -> Mock {
    Mock {
        block_writes: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn client_disconnect_does_not_cancel_auto_approved_write() {
    let mut h = harness_mock(blocking_writes(), Duration::from_secs(30)).await;
    let t = h.handle.issue_token(scope("s1", AccessMode::AutoApprove));
    let mut c = Client::connect(&h.path).await;
    c.send(&t, mutate("DELETE FROM x", None, None)).await;
    // The write is now in flight; the CLI goes away before it finishes.
    h.mock.write_started.notified().await;
    drop(c);
    tokio::time::sleep(Duration::from_millis(100)).await;
    h.mock.write_gate.notify_one();
    eventually(|| async { h.mock.writes.load(Ordering::SeqCst) == 1 }).await;
    let (stmt, outcome) = next_audit(&mut h.events).await;
    assert_eq!(stmt, "DELETE FROM x");
    assert_eq!(outcome, "executed");
}

#[tokio::test]
async fn session_closed_mid_write_audits_real_outcome() {
    for fail in [false, true] {
        let mut mock = blocking_writes();
        mock.fail_write = fail;
        let mut h = harness_mock(mock, Duration::from_secs(30)).await;
        let t = h
            .handle
            .issue_token(scope("s1", AccessMode::ApprovalRequired));
        let mut c = Client::connect(&h.path).await;
        c.send(&t, mutate("DELETE FROM x", None, Some(5))).await;
        let id = wait_pending(&h.approvals).await;
        h.approvals
            .decide(&id, ApprovalDecision::Approve)
            .await
            .unwrap();
        h.mock.write_started.notified().await;
        h.handle.revoke_token(&t).await;
        h.mock.write_gate.notify_one();
        let (stmt, outcome) = next_audit(&mut h.events).await;
        assert_eq!(stmt, "DELETE FROM x");
        if fail {
            assert_eq!(outcome, "failed: driver error: boom (session closed)");
        } else {
            assert_eq!(outcome, "executed (session closed)");
        }
    }
}

#[tokio::test]
async fn update_connection_changes_live_scope() {
    let h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::AutoApprove));
    let mut other = scope("s2", AccessMode::AutoApprove);
    other.connection_id = "c2".into();
    let other = h.handle.issue_token(other);

    let n = h
        .handle
        .update_connection("c1", "renamed", EnvTag::Prod, AccessMode::ReadOnly, 30);
    assert_eq!(n, 1);

    let status = call(&h, &t, BridgeMethod::Status).await.data.unwrap();
    assert_eq!(status["connection_name"], "renamed");
    assert_eq!(
        status["access_mode"],
        serde_json::json!(AccessMode::ReadOnly)
    );
    assert_eq!(status["env_tag"], serde_json::json!(EnvTag::Prod));
    let r = call(&h, &t, mutate("DELETE FROM x", None, None)).await;
    assert_eq!(code(&r), "read_only_blocked");
    no_driver_calls(&h);

    // Sessions on other connections keep their scope.
    let r = call(&h, &other, mutate("DELETE FROM x", None, None)).await;
    assert!(matches!(outcome(&r).state, ApprovalState::Executed { .. }));
}

/// Parks every `driver()` call until the test releases it.
struct GatedProvider {
    mock: Arc<Mock>,
    entered: tokio::sync::Notify,
    gate: tokio::sync::Notify,
}

#[async_trait]
impl DriverProvider for GatedProvider {
    async fn driver(&self, _id: &str) -> Result<Arc<dyn DriverAdapter>> {
        self.entered.notify_one();
        self.gate.notified().await;
        Ok(self.mock.clone())
    }
}

#[tokio::test]
async fn downgrade_blocks_write_in_flight_request() {
    let mock = Arc::new(Mock::default());
    let provider = Arc::new(GatedProvider {
        mock: mock.clone(),
        entered: tokio::sync::Notify::new(),
        gate: tokio::sync::Notify::new(),
    });
    let h = harness_provider(mock, provider.clone(), Duration::from_secs(30)).await;
    let t = h.handle.issue_token(scope("s1", AccessMode::AutoApprove));
    let mut c = Client::connect(&h.path).await;
    c.send(&t, mutate("DELETE FROM x", None, None)).await;
    // Passed the submit-time check; now waiting for the driver.
    provider.entered.notified().await;
    h.handle
        .update_connection("c1", "local", EnvTag::Local, AccessMode::ReadOnly, 30);
    provider.gate.notify_one();
    let r = tokio::time::timeout(Duration::from_secs(5), c.recv())
        .await
        .unwrap();
    assert_eq!(code(&r), "read_only_blocked");
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn approved_execution_uses_live_mode() {
    let h = harness().await;
    let t = h
        .handle
        .issue_token(scope("s1", AccessMode::ApprovalRequired));
    let mut c = Client::connect(&h.path).await;
    c.send(&t, mutate("DELETE FROM x", None, Some(5))).await;
    let id = wait_pending(&h.approvals).await;
    h.handle
        .update_connection("c1", "local", EnvTag::Local, AccessMode::ReadOnly, 30);
    h.approvals
        .decide(&id, ApprovalDecision::Approve)
        .await
        .unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), c.recv())
        .await
        .unwrap();
    match outcome(&r).state {
        ApprovalState::Failed { error } => assert!(error.contains("read-only"), "{error}"),
        s => panic!("unexpected {s:?}"),
    }
    match h.approvals.get(&id).await.unwrap().state {
        ApprovalState::Failed { .. } => {}
        s => panic!("unexpected {s:?}"),
    }
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

fn ws_conn(
    id: &str,
    name: &str,
    engine: EngineKind,
    access: AccessMode,
    default_db: Option<&str>,
) -> WorkspaceConnectionInfo {
    WorkspaceConnectionInfo {
        id: id.into(),
        name: name.into(),
        engine,
        env_tag: EnvTag::Local,
        access_mode: access,
        default_database: default_db.map(String::from),
        agent_query_timeout_secs: 30,
    }
}

#[tokio::test]
async fn workspace_mcp_auth_filtering_ambiguity_and_worktree_isolation() {
    let h = harness().await;
    let ws_token = generate_token();
    let wt_token = h.handle.issue_token(scope("s1", AccessMode::AutoApprove));

    h.handle.set_workspace_connections(vec![
        ws_conn(
            "c1",
            "Main DB",
            EngineKind::Postgres,
            AccessMode::ApprovalRequired,
            Some("app"),
        ),
        ws_conn(
            "c2",
            "Hidden DB",
            EngineKind::Postgres,
            AccessMode::AutoApprove,
            Some("secret"),
        ),
        ws_conn("c3", "Main DB", EngineKind::Sqlite, AccessMode::ReadOnly, None),
    ]);

    // 1. Disabled MCP rejects even the right token.
    h.handle.set_mcp_config(
        false,
        Some(ws_token.clone()),
        ["c2".into()].into_iter().collect(),
    );
    assert_eq!(
        code(&call(&h, &ws_token, BridgeMethod::ListConnections).await),
        "auth"
    );

    // 2. Enable MCP with c2 & c3 disabled so "Main DB" has no collision.
    h.handle.set_mcp_config(
        true,
        Some(ws_token.clone()),
        ["c2".into(), "c3".into()].into_iter().collect(),
    );

    let caps_resp = call(&h, &ws_token, BridgeMethod::Capabilities).await;
    assert!(caps_resp.ok, "{caps_resp:?}");
    let caps: BridgeCapabilities = serde_json::from_value(caps_resp.data.unwrap()).unwrap();
    match caps {
        BridgeCapabilities::Workspace { connections } => {
            assert_eq!(connections.len(), 1);
            assert_eq!(connections[0].id, "c1");
        }
        other => panic!("expected Workspace capabilities, got {other:?}"),
    }

    // Disabled connection `c2` cannot be queried or listed.
    assert_eq!(
        code(
            &call(
                &h,
                &ws_token,
                BridgeMethod::ListDatabases {
                    connection: "c2".into(),
                }
            )
            .await
        ),
        "bad_request"
    );

    // Disabled duplicate `c3` does NOT cause ambiguity for "Main DB".
    let dbs = call(
        &h,
        &ws_token,
        BridgeMethod::ListDatabases {
            connection: "Main DB".into(),
        },
    )
    .await;
    assert!(dbs.ok, "{dbs:?}");
    let list: Vec<String> = serde_json::from_value(dbs.data.unwrap()).unwrap();
    assert_eq!(list, vec!["app", "analytics"]);

    // Enable `c3` too -> duplicate "Main DB" requires explicit connection id.
    h.handle.set_mcp_config(
        true,
        Some(ws_token.clone()),
        ["c2".into()].into_iter().collect(),
    );
    assert_eq!(
        code(
            &call(
                &h,
                &ws_token,
                BridgeMethod::ListDatabases {
                    connection: "Main DB".into(),
                }
            )
            .await
        ),
        "bad_request"
    );

    // Workspace Status and missing connection are rejected.
    assert_eq!(
        code(&call(&h, &ws_token, BridgeMethod::Status).await),
        "bad_request"
    );
    assert_eq!(
        code(
            &call(
                &h,
                &ws_token,
                BridgeMethod::Query {
                    query: "SELECT 1".into(),
                    limit: None,
                    open_tab: false,
                    connection: None,
                    database: None,
                }
            )
            .await
        ),
        "bad_request"
    );

    // 3. Worktree token cannot call ListConnections, ListDatabases, or override connection/database.
    assert_eq!(
        code(&call(&h, &wt_token, BridgeMethod::ListConnections).await),
        "bad_request"
    );
    assert_eq!(
        code(
            &call(
                &h,
                &wt_token,
                BridgeMethod::ListDatabases {
                    connection: "c1".into()
                }
            )
            .await
        ),
        "bad_request"
    );
    assert_eq!(
        code(
            &call(
                &h,
                &wt_token,
                BridgeMethod::Query {
                    query: "SELECT 1".into(),
                    limit: None,
                    open_tab: false,
                    connection: Some("c1".into()),
                    database: None,
                }
            )
            .await
        ),
        "bad_request"
    );
}

#[tokio::test]
async fn workspace_mcp_approval_client_name_targeted_reject_and_live_toctou_guard() {
    let h = harness().await;
    let ws_token = generate_token();
    let wt_token = h
        .handle
        .issue_token(scope("inapp-tab", AccessMode::ApprovalRequired));

    h.handle.set_workspace_connections(vec![ws_conn(
        "c1",
        "Prod",
        EngineKind::Postgres,
        AccessMode::ApprovalRequired,
        Some("db"),
    )]);
    h.handle
        .set_mcp_config(true, Some(ws_token.clone()), Default::default());

    let mut c_inapp = Client::connect(&h.path).await;
    c_inapp
        .send(&wt_token, mutate("DELETE FROM inapp", None, Some(5)))
        .await;
    let inapp_id = wait_pending(&h.approvals).await;

    let mut c_mcp = Client::connect(&h.path).await;
    c_mcp
        .send_named(
            &ws_token,
            Some("Cursor".into()),
            BridgeMethod::Mutate {
                statement: "DELETE FROM mcp_item".into(),
                reason: "cleanup".into(),
                preview: None,
                wait_secs: Some(5),
                connection: Some("Prod".into()),
                database: None,
            },
        )
        .await;
    eventually(|| async { h.approvals.all_pending().await.len() == 2 }).await;

    let mcp_rec = h
        .approvals
        .all_pending()
        .await
        .into_iter()
        .find(|r| r.request.id != inapp_id)
        .unwrap();
    assert_eq!(mcp_rec.request.agent_name, "Cursor");

    // Rejecting MCP approvals on c1 leaves the in-app agent's pending approval untouched!
    assert_eq!(
        h.handle
            .reject_mcp_connection("c1", "Disabled for MCP")
            .await,
        1
    );
    let r_mcp = tokio::time::timeout(Duration::from_secs(5), c_mcp.recv())
        .await
        .unwrap();
    assert!(matches!(
        outcome(&r_mcp).state,
        ApprovalState::Rejected { .. }
    ));
    assert_eq!(
        h.approvals.get(&inapp_id).await.unwrap().state,
        ApprovalState::Pending
    );

    h.approvals
        .decide(&inapp_id, ApprovalDecision::Reject { note: None })
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), c_inapp.recv()).await;

    // TOCTOU guard in execute_when_approved: downgrading c1 to ReadOnly fails the write!
    let mut c_mcp2 = Client::connect(&h.path).await;
    c_mcp2
        .send_named(
            &ws_token,
            Some("Claude Desktop".into()),
            BridgeMethod::Mutate {
                statement: "DELETE FROM x".into(),
                reason: "test".into(),
                preview: None,
                wait_secs: Some(5),
                connection: Some("c1".into()),
                database: Some("db".into()),
            },
        )
        .await;
    let id2 = wait_pending(&h.approvals).await;
    h.handle
        .update_connection("c1", "Prod", EnvTag::Local, AccessMode::ReadOnly, 30);
    h.approvals
        .decide(&id2, ApprovalDecision::Approve)
        .await
        .unwrap();
    let r2 = tokio::time::timeout(Duration::from_secs(5), c_mcp2.recv())
        .await
        .unwrap();
    match outcome(&r2).state {
        ApprovalState::Failed { error } => assert!(error.contains("read-only"), "{error}"),
        other => panic!("expected Failed on ReadOnly downgrade, got {other:?}"),
    }
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn workspace_mcp_revoked_during_driver_await_blocks_preview_query() {
    let mock = Arc::new(Mock::default());
    let provider = Arc::new(GatedProvider {
        mock: mock.clone(),
        entered: tokio::sync::Notify::new(),
        gate: tokio::sync::Notify::new(),
    });
    let h = harness_provider(mock, provider.clone(), Duration::from_secs(30)).await;
    let ws_token = generate_token();
    h.handle.set_workspace_connections(vec![ws_conn(
        "c1",
        "Prod",
        EngineKind::Postgres,
        AccessMode::ApprovalRequired,
        Some("db"),
    )]);
    h.handle
        .set_mcp_config(true, Some(ws_token.clone()), Default::default());

    let mut c = Client::connect(&h.path).await;
    c.send_named(
        &ws_token,
        Some("Cursor".into()),
        BridgeMethod::Mutate {
            statement: "DELETE FROM x".into(),
            reason: "test".into(),
            preview: Some("SELECT 1".into()),
            wait_secs: Some(5),
            connection: Some("c1".into()),
            database: Some("db".into()),
        },
    )
    .await;

    // Wait until mutate is awaiting `drivers.driver("c1")`, then disable MCP.
    provider.entered.notified().await;
    h.handle
        .set_mcp_config(false, Some(ws_token), Default::default());
    provider.gate.notify_one();

    let r = tokio::time::timeout(Duration::from_secs(5), c.recv())
        .await
        .unwrap();
    assert_eq!(code(&r), "auth");
    // Preview SELECT must NOT have executed after MCP was disabled!
    assert_eq!(h.mock.reads.load(Ordering::SeqCst), 0);
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

fn schema_call(object: Option<&str>) -> BridgeMethod {
    BridgeMethod::Schema {
        object: object.map(String::from),
        connection: None,
        database: None,
    }
}

#[tokio::test]
async fn schema_lists_routines_without_object() {
    let h = harness_mock(
        Mock {
            with_table: true,
            with_routine: true,
            ..Default::default()
        },
        Duration::from_secs(30),
    )
    .await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(&h, &t, schema_call(None)).await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["objects"].as_array().unwrap().len(), 1);
    assert_eq!(d["routines"][0]["name"], "calc");
    assert!(d["routines"][0].get("definition").is_none());
}

#[tokio::test]
async fn schema_object_resolves_routine() {
    let h = harness_mock(
        Mock {
            with_routine: true,
            ..Default::default()
        },
        Duration::from_secs(30),
    )
    .await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(&h, &t, schema_call(Some("calc"))).await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["objects"].as_array().unwrap().len(), 0);
    assert_eq!(
        d["routines"][0]["definition"]["ddl"],
        "CREATE FUNCTION calc() ..."
    );
}

#[tokio::test]
async fn schema_object_missing_everywhere_errors() {
    let h = harness().await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(&h, &t, schema_call(Some("nope"))).await;
    assert_eq!(code(&r), "driver");
    assert!(r.error.unwrap().message.contains("object not found: nope"));
}

#[tokio::test]
async fn schema_object_missing_suggests_close_names() {
    let h = harness_mock(
        Mock {
            with_table: true,
            with_routine: true,
            ..Default::default()
        },
        Duration::from_secs(30),
    )
    .await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(&h, &t, schema_call(Some("T2"))).await;
    assert_eq!(code(&r), "driver");
    let msg = r.error.unwrap().message;
    assert!(msg.contains("object not found: T2"), "{msg}");
    assert!(msg.contains("did you mean: t?"), "{msg}");

    let r = call(&h, &t, schema_call(Some("calcs"))).await;
    assert!(r.error.unwrap().message.contains("did you mean: calc?"));
}

#[tokio::test]
async fn schema_routine_failure_keeps_tables() {
    let h = harness_mock(
        Mock {
            with_table: true,
            fail_list_routines: true,
            ..Default::default()
        },
        Duration::from_secs(30),
    )
    .await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(&h, &t, schema_call(None)).await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["objects"].as_array().unwrap().len(), 1);
    assert!(d.get("routines").is_none());
}

#[tokio::test]
async fn schema_real_error_not_hidden_by_routine_match() {
    let h = harness_mock(
        Mock {
            with_routine: true,
            fail_get_schema: true,
            ..Default::default()
        },
        Duration::from_secs(30),
    )
    .await;
    let t = h.handle.issue_token(scope("s1", AccessMode::ReadOnly));
    let r = call(&h, &t, schema_call(Some("calc"))).await;
    assert_eq!(code(&r), "driver");
    assert!(r.error.unwrap().message.contains("connection reset"));
}

#[tokio::test]
async fn mongo_and_redis_queries_and_implicit_default_db_route_through_bridge() {
    let h = harness().await;
    let tok = generate_token();
    h.handle.set_mcp_config(true, Some(tok.clone()), Default::default());
    h.handle.set_workspace_connections(vec![
        manta_core::ipc::WorkspaceConnectionInfo {
            id: "rd1".into(),
            name: "Local Redis".into(),
            engine: EngineKind::Redis,
            env_tag: EnvTag::Local,
            access_mode: AccessMode::ApprovalRequired,
            default_database: None,
            agent_query_timeout_secs: 30,
        },
        manta_core::ipc::WorkspaceConnectionInfo {
            id: "mg1".into(),
            name: "Local Mongo".into(),
            engine: EngineKind::MongoDb,
            env_tag: EnvTag::Local,
            access_mode: AccessMode::ApprovalRequired,
            default_database: None,
            agent_query_timeout_secs: 30,
        },
    ]);

    // Redis read without explicit database falls back to `db0` and executes.
    let r = call(
        &h,
        &tok,
        BridgeMethod::Query {
            query: "GET user:1".into(),
            limit: None,
            open_tab: false,
            connection: Some("rd1".into()),
            database: None,
        },
    )
    .await;
    assert!(r.ok, "expected Redis GET to succeed: {r:?}");

    // Redis write on Query is rejected.
    let r = call(
        &h,
        &tok,
        BridgeMethod::Query {
            query: "SET user:1 x".into(),
            limit: None,
            open_tab: false,
            connection: Some("rd1".into()),
            database: None,
        },
    )
    .await;
    assert_eq!(code(&r), "query_rejected");

    // Redis write with GET preview routes into Approvals.
    let r = call(
        &h,
        &tok,
        BridgeMethod::Mutate {
            statement: "SET user:1 x".into(),
            reason: "update cache".into(),
            preview: Some("GET user:1".into()),
            wait_secs: Some(1),
            connection: Some("rd1".into()),
            database: None,
        },
    )
    .await;
    assert!(r.ok, "expected Redis mutate to submit approval: {r:?}");
    assert!(matches!(outcome(&r).state, ApprovalState::Pending));

    // MongoDB read without explicit database falls back to `test` and succeeds; deleteOne rejected on Query.
    let r = call(
        &h,
        &tok,
        BridgeMethod::Query {
            query: r#"db.users.find({"active": true})"#.into(),
            limit: None,
            open_tab: false,
            connection: Some("mg1".into()),
            database: None,
        },
    )
    .await;
    assert!(r.ok, "expected Mongo find to succeed: {r:?}");

    let r = call(
        &h,
        &tok,
        BridgeMethod::Query {
            query: r#"db.users.deleteOne({"_id": "1"})"#.into(),
            limit: None,
            open_tab: false,
            connection: Some("mg1".into()),
            database: None,
        },
    )
    .await;
    assert_eq!(code(&r), "query_rejected");
}

#[tokio::test]
async fn concurrent_parallel_clients_all_succeed() {
    let h = harness().await;
    let tok = h.handle.issue_token(scope("s-burst", AccessMode::ReadOnly));
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let path = h.path.clone();
        let token = tok.clone();
        set.spawn(async move {
            let resp = Client::connect(&path)
                .await
                .call(&token, BridgeMethod::Status)
                .await;
            assert!(resp.ok, "{resp:?}");
        });
    }
    while let Some(res) = set.join_next().await {
        res.unwrap();
    }
}

// ---------- in-app agent cross-connection ----------

/// Reports `connected` ids as open and counts every `driver()` call.
struct ConnectedProvider {
    mock: Arc<Mock>,
    connected: std::collections::HashSet<String>,
    calls: AtomicUsize,
}

#[async_trait]
impl DriverProvider for ConnectedProvider {
    async fn driver(&self, _id: &str) -> Result<Arc<dyn DriverAdapter>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.mock.clone())
    }
    fn is_connected(&self, connection_id: &str) -> bool {
        self.connected.contains(connection_id)
    }
}

/// Tab `s1` on `c1`; catalog `conns`; `excluded` ids; cross flag on.
async fn cross_harness(
    tab_access: AccessMode,
    conns: Vec<WorkspaceConnectionInfo>,
    connected: &[&str],
    excluded: &[&str],
) -> (H, Arc<ConnectedProvider>, String) {
    let mock = Arc::new(Mock::default());
    let provider = Arc::new(ConnectedProvider {
        mock: mock.clone(),
        connected: connected.iter().map(|s| s.to_string()).collect(),
        calls: AtomicUsize::new(0),
    });
    let h = harness_provider(mock, provider.clone(), Duration::from_secs(30)).await;
    h.handle.set_workspace_connections(conns);
    h.handle.set_mcp_config(
        false,
        None,
        excluded.iter().map(|s| s.to_string()).collect(),
    );
    h.handle.set_agent_cross_connection(true);
    let t = h.handle.issue_token(scope("s1", tab_access));
    (h, provider, t)
}

fn pg(id: &str, name: &str, access: AccessMode) -> WorkspaceConnectionInfo {
    ws_conn(id, name, EngineKind::Postgres, access, Some("app"))
}

fn query_on(conn: &str, db: Option<&str>, open_tab: bool) -> BridgeMethod {
    BridgeMethod::Query {
        query: "SELECT 1".into(),
        limit: None,
        open_tab,
        connection: Some(conn.into()),
        database: db.map(String::from),
    }
}

fn mutate_on(conn: &str, wait: Option<u64>) -> BridgeMethod {
    BridgeMethod::Mutate {
        statement: "DELETE FROM x".into(),
        reason: "because".into(),
        preview: None,
        wait_secs: wait,
        connection: Some(conn.into()),
        database: None,
    }
}

fn list_ids(r: &BridgeResponse) -> Vec<String> {
    assert!(r.ok, "{r:?}");
    let conns: Vec<WorkspaceConnectionInfo> =
        serde_json::from_value(r.data.clone().unwrap()).unwrap();
    conns.into_iter().map(|c| c.id).collect()
}

#[tokio::test]
async fn agent_cross_off_rejects_override() {
    let (h, _, t) = cross_harness(
        AccessMode::AutoApprove,
        vec![pg("c2", "Other", AccessMode::AutoApprove)],
        &["c2"],
        &[],
    )
    .await;
    h.handle.set_agent_cross_connection(false);
    let r = call(&h, &t, query_on("c2", None, false)).await;
    assert_eq!(code(&r), "bad_request");
    assert!(
        r.error
            .unwrap()
            .message
            .contains("worktree-scoped token cannot override connection or database")
    );
}

#[tokio::test]
async fn agent_cross_query_uses_target_access_mode() {
    let (h, _, t) = cross_harness(
        AccessMode::AutoApprove,
        vec![pg("c2", "Other", AccessMode::ReadOnly)],
        &["c2"],
        &[],
    )
    .await;
    let r = call(&h, &t, query_on("c2", None, false)).await;
    assert!(r.ok, "{r:?}");
    let r = call(&h, &t, mutate_on("c2", None)).await;
    assert_eq!(code(&r), "read_only_blocked");
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agent_cross_not_open_refused_without_driver() {
    let (h, p, t) = cross_harness(
        AccessMode::AutoApprove,
        vec![pg("c3", "Closed", AccessMode::AutoApprove)],
        &[],
        &[],
    )
    .await;
    let r = call(&h, &t, query_on("c3", None, false)).await;
    assert_eq!(code(&r), "bad_request");
    assert!(r.error.unwrap().message.contains("is not open in Manta"));
    let r = call(&h, &t, mutate_on("Closed", None)).await;
    assert_eq!(code(&r), "bad_request");
    let r = call(
        &h,
        &t,
        BridgeMethod::ListDatabases {
            connection: "c3".into(),
        },
    )
    .await;
    assert_eq!(code(&r), "bad_request");
    assert_eq!(p.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agent_cross_excluded_hidden() {
    let (h, _, t) = cross_harness(
        AccessMode::AutoApprove,
        vec![
            pg("c1", "local", AccessMode::AutoApprove),
            pg("c2", "Hidden", AccessMode::AutoApprove),
            pg("c3", "Open", AccessMode::AutoApprove),
            pg("c4", "Closed", AccessMode::AutoApprove),
        ],
        &["c1", "c2", "c3"],
        &["c2"],
    )
    .await;
    let r = call(&h, &t, query_on("c2", None, false)).await;
    assert_eq!(code(&r), "bad_request");
    assert!(!r.error.unwrap().message.contains("Hidden"));
    let ids = list_ids(&call(&h, &t, BridgeMethod::ListConnections).await);
    assert_eq!(ids, vec!["c1".to_string(), "c3".to_string()]);
    let r = call(
        &h,
        &t,
        BridgeMethod::ListDatabases {
            connection: "c3".into(),
        },
    )
    .await;
    assert!(r.ok, "{r:?}");
}

#[tokio::test]
async fn agent_cross_own_connection_always_allowed() {
    let (mut h, _, t) = cross_harness(
        AccessMode::AutoApprove,
        vec![pg("c1", "local", AccessMode::AutoApprove)],
        &[],
        &["c1"],
    )
    .await;
    for selector in ["c1", "local", "LOCAL"] {
        let r = call(&h, &t, query_on(selector, Some("other"), true)).await;
        assert!(r.ok, "{selector}: {r:?}");
        let ev = loop {
            let ev = tokio::time::timeout(Duration::from_secs(3), h.events.recv())
                .await
                .expect("no event")
                .expect("closed");
            if let UiEvent::OpenQueryResultTab {
                worktree,
                agent_session_id,
                ..
            } = ev
            {
                break (worktree, agent_session_id);
            }
        };
        assert_eq!(ev.0, WorktreeKey::new("c1", "other"));
        assert_eq!(ev.1.as_deref(), Some("s1"));
    }
    // Own connection lists databases even when excluded and not open.
    let r = call(
        &h,
        &t,
        BridgeMethod::ListDatabases {
            connection: "c1".into(),
        },
    )
    .await;
    assert!(r.ok, "{r:?}");
}

#[tokio::test]
async fn agent_cross_approval_owned_by_tab() {
    let (h, _, t) = cross_harness(
        AccessMode::AutoApprove,
        vec![pg("c2", "Other", AccessMode::ApprovalRequired)],
        &["c2"],
        &[],
    )
    .await;
    let t2 = h.handle.issue_token(scope("s2", AccessMode::AutoApprove));
    let r = call(&h, &t, mutate_on("c2", Some(1))).await;
    let id = outcome(&r).approval_id.unwrap();
    let rec = h.approvals.get(&id).await.unwrap();
    assert_eq!(rec.request.agent_session_id, "s1");
    assert_eq!(rec.request.worktree.connection_id, "c2");
    let wait = || BridgeMethod::Wait {
        approval_id: id.clone(),
        wait_secs: Some(1),
    };
    let r = call(&h, &t2, wait()).await;
    assert_eq!(code(&r), "approval_not_found");
    let r = call(&h, &t, wait()).await;
    assert!(r.ok, "{r:?}");
}

#[tokio::test]
async fn agent_cross_switch_off_before_approve_refuses_write() {
    let (h, p, t) = cross_harness(
        AccessMode::ApprovalRequired,
        vec![pg("c2", "Other", AccessMode::ApprovalRequired)],
        &["c2"],
        &[],
    )
    .await;
    let mut cross = Client::connect(&h.path).await;
    cross.send(&t, mutate_on("c2", Some(5))).await;
    let cross_id = wait_pending(&h.approvals).await;
    let mut tab = Client::connect(&h.path).await;
    tab.send(&t, mutate("DELETE FROM y", None, Some(5))).await;
    let mut tab_id = String::new();
    eventually(|| {
        let a = h.approvals.clone();
        async move { a.all_pending().await.len() == 2 }
    })
    .await;
    for r in h.approvals.all_pending().await {
        if r.request.id != cross_id {
            tab_id = r.request.id;
        }
    }

    h.handle.set_agent_cross_connection(false);
    let calls = p.calls.load(Ordering::SeqCst);
    h.approvals
        .decide(&cross_id, ApprovalDecision::Approve)
        .await
        .unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), cross.recv())
        .await
        .unwrap();
    assert!(
        matches!(outcome(&r).state, ApprovalState::Failed { .. }),
        "{r:?}"
    );
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
    assert_eq!(p.calls.load(Ordering::SeqCst), calls);
    assert!(matches!(
        h.approvals.get(&tab_id).await.unwrap().state,
        ApprovalState::Pending
    ));
}

#[tokio::test]
async fn agent_cross_switch_off_refuses_own_database_override() {
    let (h, _, t) = cross_harness(AccessMode::ApprovalRequired, vec![], &[], &[]).await;
    let mut other_db = Client::connect(&h.path).await;
    other_db
        .send(
            &t,
            BridgeMethod::Mutate {
                statement: "DELETE FROM x".into(),
                reason: "because".into(),
                preview: None,
                wait_secs: Some(5),
                connection: None,
                database: Some("other".into()),
            },
        )
        .await;
    let override_id = wait_pending(&h.approvals).await;
    let mut tab = Client::connect(&h.path).await;
    tab.send(&t, mutate("DELETE FROM y", None, Some(5))).await;
    eventually(|| {
        let a = h.approvals.clone();
        async move { a.all_pending().await.len() == 2 }
    })
    .await;
    let tab_id = h
        .approvals
        .all_pending()
        .await
        .into_iter()
        .find(|r| r.request.id != override_id)
        .unwrap()
        .request
        .id;

    h.handle.set_agent_cross_connection(false);
    h.approvals
        .decide(&override_id, ApprovalDecision::Approve)
        .await
        .unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), other_db.recv())
        .await
        .unwrap();
    assert!(
        matches!(outcome(&r).state, ApprovalState::Failed { .. }),
        "{r:?}"
    );
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
    assert!(matches!(
        h.approvals.get(&tab_id).await.unwrap().state,
        ApprovalState::Pending
    ));
}

#[tokio::test]
async fn agent_cross_duplicate_own_name_is_ambiguous() {
    let (h, _, t) = cross_harness(
        AccessMode::AutoApprove,
        vec![pg("c2", "local", AccessMode::AutoApprove)],
        &["c2"],
        &[],
    )
    .await;
    let r = call(&h, &t, query_on("local", None, false)).await;
    assert_eq!(code(&r), "bad_request");
    assert!(
        r.error.unwrap().message.contains("specify the connection id"),
    );
}

#[tokio::test]
async fn agent_cross_case_variant_name_targets_other_connection() {
    let (h, _, _) = cross_harness(
        AccessMode::AutoApprove,
        vec![pg("c2", "STAGING", AccessMode::ReadOnly)],
        &["c2"],
        &[],
    )
    .await;
    let t = h.handle.issue_token(SessionScope {
        connection_name: "staging".into(),
        ..scope("s1", AccessMode::AutoApprove)
    });
    let r = call(&h, &t, mutate_on("STAGING", None)).await;
    assert_eq!(code(&r), "read_only_blocked", "{r:?}");
    assert_eq!(h.mock.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agent_cross_excluded_duplicate_name_not_ambiguous() {
    let (h, _, t) = cross_harness(
        AccessMode::AutoApprove,
        vec![pg("c2", "local", AccessMode::AutoApprove)],
        &["c2"],
        &["c2"],
    )
    .await;
    let r = call(&h, &t, query_on("local", None, false)).await;
    assert!(r.ok, "{r:?}");
}

#[tokio::test]
async fn agent_cross_capabilities_flag() {
    let (h, _, t) = cross_harness(AccessMode::AutoApprove, vec![], &[], &[]).await;
    for on in [true, false] {
        h.handle.set_agent_cross_connection(on);
        let r = call(&h, &t, BridgeMethod::Capabilities).await;
        assert!(r.ok, "{r:?}");
        match serde_json::from_value::<BridgeCapabilities>(r.data.unwrap()).unwrap() {
            BridgeCapabilities::Worktree(s) => assert_eq!(s.cross_connection, on),
            other => panic!("expected Worktree, got {other:?}"),
        }
        let r = call(&h, &t, BridgeMethod::Status).await;
        assert_eq!(r.data.unwrap()["cross_connection"], on);
    }
}
