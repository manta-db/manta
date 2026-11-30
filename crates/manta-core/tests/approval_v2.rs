use std::time::Duration;

use manta_core::MantaError;
use manta_core::approval::{
    ApprovalDecision, ApprovalEvent, ApprovalManager, ApprovalRequest, ApprovalState,
};
use manta_core::classifier::StatementKind;
use manta_core::connection::{EngineKind, WorktreeKey};
use manta_core::driver::QueryResult;

fn req(session: &str, stmt: &str) -> ApprovalRequest {
    ApprovalRequest::new(
        WorktreeKey::new("c1", "db"),
        session,
        EngineKind::Sqlite,
        "claude",
        stmt,
        StatementKind::Write,
        "reason",
    )
}

fn mgr() -> ApprovalManager {
    ApprovalManager::new(Duration::from_secs(1800))
}

#[tokio::test(start_paused = true)]
async fn approve_moves_to_executing_then_complete_to_executed() {
    let m = mgr();
    let id = m.submit(req("s", "DELETE FROM t")).await;
    let rec = m.decide(&id, ApprovalDecision::Approve).await.unwrap();
    assert_eq!(
        rec.state,
        ApprovalState::Executing {
            statement: "DELETE FROM t".into(),
            edited: false
        }
    );
    let result = QueryResult {
        rows_affected: 3,
        ..Default::default()
    };
    let rec = m.complete(&id, Ok(result.clone())).await.unwrap();
    assert_eq!(
        rec.state,
        ApprovalState::Executed {
            result: result.clone()
        }
    );
    assert_eq!(
        m.get(&id).await.unwrap().state,
        ApprovalState::Executed { result }
    );
}

#[tokio::test(start_paused = true)]
async fn complete_err_moves_to_failed() {
    let m = mgr();
    let id = m.submit(req("s", "x")).await;
    m.decide(&id, ApprovalDecision::Approve).await.unwrap();
    let rec = m.complete(&id, Err("boom".into())).await.unwrap();
    assert_eq!(
        rec.state,
        ApprovalState::Failed {
            error: "boom".into()
        }
    );
}

#[tokio::test(start_paused = true)]
async fn edit_and_approve_carries_edited_statement() {
    let m = mgr();
    let id = m.submit(req("s", "UPDATE t SET a=1")).await;
    let rec = m
        .decide(
            &id,
            ApprovalDecision::EditAndApprove {
                statement: "UPDATE t SET a=2".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        rec.state,
        ApprovalState::Executing {
            statement: "UPDATE t SET a=2".into(),
            edited: true
        }
    );
}

#[tokio::test(start_paused = true)]
async fn reject_returns_note() {
    let m = mgr();
    let id = m.submit(req("s", "x")).await;
    let rec = m
        .decide(
            &id,
            ApprovalDecision::Reject {
                note: Some("too broad".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        rec.state,
        ApprovalState::Rejected {
            note: Some("too broad".into())
        }
    );
}

#[tokio::test(start_paused = true)]
async fn wait_until_terminal_times_out_while_pending_and_can_be_called_again() {
    let m = mgr();
    let id = m.submit(req("s", "x")).await;
    let rec = m
        .wait_until_terminal(&id, Duration::from_secs(90))
        .await
        .unwrap();
    assert_eq!(rec.state, ApprovalState::Pending);
    assert_eq!(m.all_pending().await.len(), 1);
    assert_eq!(m.get(&id).await.unwrap().active_waiters, 0);

    m.decide(&id, ApprovalDecision::Approve).await.unwrap();
    m.complete(&id, Ok(QueryResult::default())).await.unwrap();
    let rec = m
        .wait_until_terminal(&id, Duration::from_secs(90))
        .await
        .unwrap();
    assert!(matches!(rec.state, ApprovalState::Executed { .. }));
}

#[tokio::test(start_paused = true)]
async fn dropped_waiter_decrements_active_waiters() {
    let m = mgr();
    let id = m.submit(req("s", "x")).await;
    let (m2, id2) = (m.clone(), id.clone());
    let h =
        tokio::spawn(async move { m2.wait_until_terminal(&id2, Duration::from_secs(90)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(m.get(&id).await.unwrap().active_waiters, 1);
    h.abort();
    let _ = h.await;
    let rec = m.get(&id).await.unwrap();
    assert_eq!(rec.active_waiters, 0);
    assert_eq!(rec.state, ApprovalState::Pending);
}

#[tokio::test(start_paused = true)]
async fn double_decide_and_decide_after_expiry_fail() {
    let m = mgr();
    let id = m.submit(req("s", "x")).await;
    m.decide(&id, ApprovalDecision::Approve).await.unwrap();
    assert!(matches!(
        m.decide(&id, ApprovalDecision::Approve).await,
        Err(MantaError::ApprovalNotPending(_))
    ));

    let short = ApprovalManager::new(Duration::from_secs(1));
    let id = short.submit(req("s", "x")).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(short.get(&id).await.unwrap().state, ApprovalState::Expired);
    assert!(matches!(
        short.decide(&id, ApprovalDecision::Approve).await,
        Err(MantaError::ApprovalNotPending(_))
    ));
    assert!(matches!(
        short.complete(&id, Ok(QueryResult::default())).await,
        Err(MantaError::ApprovalNotPending(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_approve_only_one_wins() {
    let m = mgr();
    let id = m.submit(req("s", "x")).await;
    let mut hs = vec![];
    for _ in 0..10 {
        let (m, id) = (m.clone(), id.clone());
        hs.push(tokio::spawn(async move {
            m.decide(&id, ApprovalDecision::Approve).await.is_ok()
        }));
    }
    let mut wins = 0;
    for h in hs {
        if h.await.unwrap() {
            wins += 1;
        }
    }
    assert_eq!(wins, 1);
}

#[tokio::test(start_paused = true)]
async fn close_session_cancels_pending_and_forgets_records() {
    let m = mgr();
    let id1 = m.submit(req("s1", "x")).await;
    let id2 = m.submit(req("s2", "y")).await;
    let (m2, id1c) = (m.clone(), id1.clone());
    let h =
        tokio::spawn(async move { m2.wait_until_terminal(&id1c, Duration::from_secs(90)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;

    assert_eq!(m.close_session("s1").await, 1);
    assert!(m.get(&id1).await.is_none());
    assert_eq!(m.get(&id2).await.unwrap().state, ApprovalState::Pending);
    assert!(m.records_for_session("s1").await.is_empty());
    assert_eq!(m.records_for_session("s2").await.len(), 1);
    let rec = h.await.unwrap().unwrap();
    assert_eq!(rec.state, ApprovalState::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn events_emitted_on_every_change() {
    let m = mgr();
    let mut rx = m.subscribe();
    let id = m.submit(req("s", "x")).await;
    let ApprovalEvent::Changed(r) = rx.recv().await.unwrap();
    assert_eq!(r.state, ApprovalState::Pending);

    let (m2, id2) = (m.clone(), id.clone());
    let h =
        tokio::spawn(async move { m2.wait_until_terminal(&id2, Duration::from_secs(90)).await });
    let ApprovalEvent::Changed(r) = rx.recv().await.unwrap();
    assert_eq!(r.active_waiters, 1);

    m.decide(&id, ApprovalDecision::Approve).await.unwrap();
    let ApprovalEvent::Changed(r) = rx.recv().await.unwrap();
    assert!(matches!(r.state, ApprovalState::Executing { .. }));

    m.complete(&id, Ok(QueryResult::default())).await.unwrap();
    let ApprovalEvent::Changed(r) = rx.recv().await.unwrap();
    assert!(matches!(r.state, ApprovalState::Executed { .. }));
    h.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn wait_on_unknown_id_is_not_found() {
    let m = mgr();
    assert!(matches!(
        m.wait_until_terminal("nope", Duration::from_secs(1)).await,
        Err(MantaError::ApprovalNotFound(_))
    ));
    assert!(matches!(
        m.wait_for_decision("nope").await,
        Err(MantaError::ApprovalNotFound(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn wait_for_decision_returns_executing_state() {
    let m = mgr();
    let id = m.submit(req("s", "x")).await;
    let (m2, id2) = (m.clone(), id.clone());
    let h = tokio::spawn(async move { m2.wait_for_decision(&id2).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(m.get(&id).await.unwrap().active_waiters, 0);
    m.decide(&id, ApprovalDecision::Approve).await.unwrap();
    assert!(matches!(
        h.await.unwrap().unwrap(),
        ApprovalState::Executing { .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn waiting_since_is_set_by_first_waiter_and_cleared_by_last() {
    let m = mgr();
    let id = m.submit(req("s", "x")).await;
    assert_eq!(m.get(&id).await.unwrap().waiting_since_ms, None);

    let (m1, id1) = (m.clone(), id.clone());
    let first =
        tokio::spawn(async move { m1.wait_until_terminal(&id1, Duration::from_secs(90)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let since = m.get(&id).await.unwrap().waiting_since_ms;
    assert!(since.is_some());

    // A second concurrent waiter keeps the original start.
    let (m2, id2) = (m.clone(), id.clone());
    let second =
        tokio::spawn(async move { m2.wait_until_terminal(&id2, Duration::from_secs(90)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let rec = m.get(&id).await.unwrap();
    assert_eq!(rec.active_waiters, 2);
    assert_eq!(rec.waiting_since_ms, since);

    first.abort();
    let _ = first.await;
    assert_eq!(m.get(&id).await.unwrap().waiting_since_ms, since);
    second.abort();
    let _ = second.await;
    let rec = m.get(&id).await.unwrap();
    assert_eq!(rec.active_waiters, 0);
    assert_eq!(rec.waiting_since_ms, None);
}

#[tokio::test(start_paused = true)]
async fn first_waiter_records_its_wait_secs() {
    let m = mgr();
    let id = m.submit(req("s", "x")).await;
    let (m1, id1) = (m.clone(), id.clone());
    let first =
        tokio::spawn(async move { m1.wait_until_terminal(&id1, Duration::from_secs(30)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(m.get(&id).await.unwrap().request.wait_secs, 30);

    // A concurrent waiter does not restart the countdown.
    let (m2, id2) = (m.clone(), id.clone());
    let second =
        tokio::spawn(async move { m2.wait_until_terminal(&id2, Duration::from_secs(5)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(m.get(&id).await.unwrap().request.wait_secs, 30);
    first.abort();
    second.abort();
    let _ = (first.await, second.await);

    // The next `manta wait` brings its own value.
    let (m3, id3) = (m.clone(), id.clone());
    let third =
        tokio::spawn(async move { m3.wait_until_terminal(&id3, Duration::from_secs(120)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(m.get(&id).await.unwrap().request.wait_secs, 120);
    third.abort();
}

#[tokio::test(start_paused = true)]
async fn reject_pending_for_connection() {
    let m = mgr();
    let on = |conn: &str, stmt: &str| {
        let mut r = req("s", stmt);
        r.worktree = WorktreeKey::new(conn, "db");
        r
    };
    let a1 = m.submit(on("A", "DELETE FROM a1")).await;
    let a2 = m.submit(on("A", "DELETE FROM a2")).await;
    let b = m.submit(on("B", "DELETE FROM b")).await;
    let running = m.submit(on("A", "DELETE FROM run")).await;
    m.decide(&running, ApprovalDecision::Approve).await.unwrap();
    let mut events = m.subscribe();

    let note = "Connection changed to read-only";
    assert_eq!(m.reject_pending_for_connection("A", note).await, 2);

    for id in [&a1, &a2] {
        assert_eq!(
            m.get(id).await.unwrap().state,
            ApprovalState::Rejected {
                note: Some(note.into())
            }
        );
    }
    assert_eq!(m.get(&b).await.unwrap().state, ApprovalState::Pending);
    assert_eq!(
        m.get(&running).await.unwrap().state,
        ApprovalState::Executing {
            statement: "DELETE FROM run".into(),
            edited: false
        }
    );
    let mut published = Vec::new();
    while let Ok(ApprovalEvent::Changed(rec)) = events.try_recv() {
        published.push(rec.request.id);
    }
    published.sort();
    let mut expected = vec![a1, a2];
    expected.sort();
    assert_eq!(published, expected);
}

#[tokio::test(start_paused = true)]
async fn reject_pending_for_connection_session_leaves_other_sessions_untouched() {
    let m = mgr();
    let on = |conn: &str, session: &str, stmt: &str| {
        let mut r = req(session, stmt);
        r.worktree = WorktreeKey::new(conn, "db1");
        r
    };
    let mcp_a = m.submit(on("A", "mcp-workspace", "DELETE FROM a")).await;
    let inapp_a = m.submit(on("A", "claude-tab-1", "DELETE FROM b")).await;
    let mcp_b = m.submit(on("B", "mcp-workspace", "DELETE FROM c")).await;

    let note = "Connection disabled for MCP";
    assert_eq!(
        m.reject_pending_for_connection_session("A", "mcp-workspace", note)
            .await,
        1
    );

    assert_eq!(
        m.get(&mcp_a).await.unwrap().state,
        ApprovalState::Rejected {
            note: Some(note.into())
        }
    );
    assert_eq!(m.get(&inapp_a).await.unwrap().state, ApprovalState::Pending);
    assert_eq!(m.get(&mcp_b).await.unwrap().state, ApprovalState::Pending);
}
