#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use manta_bridge::{BridgeConfig, BridgeHandle, BridgeServer, SessionScope};
use manta_core::approval::{ApprovalDecision, ApprovalManager, ApprovalState};
use manta_core::connection::{AccessMode, EngineKind, EnvTag, WorktreeKey};
use manta_core::driver::{
    CellEdit, DriverAdapter, DriverCapabilities, DriverProvider, PageRequest, QueryResult,
    SchemaSummary,
};
use manta_core::ipc::{BridgeMethod, BridgeRequest, BridgeResponse, MutateOutcome, UiEvent};
use manta_core::{MantaError, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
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
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.block_reads {
            self.read_started.notify_one();
            self.read_gate.notified().await;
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
    }
}

struct Client {
    r: BufReader<OwnedReadHalf>,
    w: OwnedWriteHalf,
}

impl Client {
    async fn connect(path: &PathBuf) -> Self {
        let (r, w) = UnixStream::connect(path).await.unwrap().into_split();
        Self {
            r: BufReader::new(r),
            w,
        }
    }
    async fn send(&mut self, token: &str, method: BridgeMethod) {
        let req = BridgeRequest {
            id: "r1".into(),
            token: token.into(),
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
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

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
        },
    )
    .await;
    assert!(r.ok, "{r:?}");
    let res: QueryResult = serde_json::from_value(r.data.unwrap()).unwrap();
    assert_eq!(res.execution_time_ms, 7);
    assert_eq!(h.mock.reads.load(Ordering::SeqCst), 1);
    match h.events.recv().await.unwrap() {
        UiEvent::OpenQueryResultTab { worktree, .. } => {
            assert_eq!(worktree, WorktreeKey::new("c1", "db"))
        }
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
            .call(&token, BridgeMethod::Schema { object: None })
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
        .update_connection("c1", "renamed", EnvTag::Prod, AccessMode::ReadOnly);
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
        .update_connection("c1", "local", EnvTag::Local, AccessMode::ReadOnly);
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
        .update_connection("c1", "local", EnvTag::Local, AccessMode::ReadOnly);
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
