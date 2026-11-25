use std::time::Duration;

use manta_core::approval::{
    ApprovalDecision, ApprovalEvent, ApprovalManager, ApprovalPreview, ApprovalRequest,
    ApprovalStatus,
};
use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{EngineKind, WorktreeKey};
use manta_core::driver::{ColumnInfo, QueryResult, Value};

#[test]
fn read_queries_classify_as_read() {
    for engine in [
        EngineKind::Postgres,
        EngineKind::MySql,
        EngineKind::MariaDb,
        EngineKind::Sqlite,
        EngineKind::MsSql,
        EngineKind::ClickHouse,
        EngineKind::DuckDb,
    ] {
        let simple = QueryClassifier::classify(engine, "SELECT 1");
        assert_eq!(simple.kind, StatementKind::Read, "engine={engine:?}");
        assert_eq!(simple.statement_count, 1);

        let cte =
            QueryClassifier::classify(engine, "WITH cte AS (SELECT 1 AS n) SELECT * FROM cte");
        assert_eq!(cte.kind, StatementKind::Read, "engine={engine:?}");

        let explain = QueryClassifier::classify(engine, "EXPLAIN SELECT * FROM users");
        assert_eq!(explain.kind, StatementKind::Read, "engine={engine:?}");
    }

    let pg_show = QueryClassifier::classify(EngineKind::Postgres, "SHOW search_path");
    assert_eq!(pg_show.kind, StatementKind::Read);

    let mysql_show = QueryClassifier::classify(EngineKind::MySql, "SHOW TABLES");
    assert_eq!(mysql_show.kind, StatementKind::Read);

    let mysql_desc = QueryClassifier::classify(EngineKind::MySql, "DESCRIBE orders");
    assert_eq!(mysql_desc.kind, StatementKind::Read);

    let pg_desc = QueryClassifier::classify(EngineKind::Postgres, "DESCRIBE orders");
    assert_eq!(pg_desc.kind, StatementKind::Read);
}

#[test]
fn cte_write_smuggling_classifies_as_write() {
    let cte_delete = QueryClassifier::classify(
        EngineKind::Postgres,
        "WITH deleted AS (DELETE FROM users RETURNING *) SELECT * FROM deleted;",
    );
    assert_eq!(cte_delete.kind, StatementKind::Write);

    let cte_update = QueryClassifier::classify(
        EngineKind::Postgres,
        "WITH u AS (UPDATE orders SET total = 0 RETURNING id) SELECT * FROM u;",
    );
    assert_eq!(cte_update.kind, StatementKind::Write);

    let nested_cte_insert = QueryClassifier::classify(
        EngineKind::Sqlite,
        "WITH outer_cte AS (WITH inner_cte AS (INSERT INTO audit_log (msg) VALUES ('x') RETURNING id) SELECT * FROM inner_cte) SELECT * FROM outer_cte;",
    );
    assert_eq!(nested_cte_insert.kind, StatementKind::Write);

    let subquery_cte_delete = QueryClassifier::classify(
        EngineKind::Postgres,
        "SELECT * FROM (WITH d AS (DELETE FROM sessions RETURNING id) SELECT * FROM d) sub;",
    );
    assert_eq!(subquery_cte_delete.kind, StatementKind::Write);

    let select_into = QueryClassifier::classify(
        EngineKind::Postgres,
        "SELECT * INTO users_backup FROM users;",
    );
    assert_eq!(select_into.kind, StatementKind::Write);

    let explain_analyze_write = QueryClassifier::classify(
        EngineKind::Postgres,
        "EXPLAIN ANALYZE DELETE FROM users WHERE id = 1;",
    );
    assert_eq!(explain_analyze_write.kind, StatementKind::Write);
}

#[test]
fn multi_statement_mixed_read_and_write_classifies_as_write_or_ddl() {
    let mixed_ddl = QueryClassifier::classify(EngineKind::Postgres, "SELECT 1; DROP TABLE users;");
    assert_eq!(mixed_ddl.kind, StatementKind::Ddl);
    assert_eq!(mixed_ddl.statement_count, 2);

    let mixed_write =
        QueryClassifier::classify(EngineKind::Postgres, "SELECT 1; DELETE FROM orders;");
    assert_eq!(mixed_write.kind, StatementKind::Write);
    assert_eq!(mixed_write.statement_count, 2);

    let write_then_ddl = QueryClassifier::classify(
        EngineKind::MySql,
        "INSERT INTO logs (msg) VALUES ('hi'); TRUNCATE TABLE logs;",
    );
    assert_eq!(write_then_ddl.kind, StatementKind::Ddl);
}

#[test]
fn session_switch_commands_classify_as_session_switch() {
    let mysql_use = QueryClassifier::classify(EngineKind::MySql, "USE other_db;");
    assert_eq!(mysql_use.kind, StatementKind::SessionSwitch);

    let pg_set = QueryClassifier::classify(EngineKind::Postgres, "SET search_path TO evil;");
    assert_eq!(pg_set.kind, StatementKind::SessionSwitch);

    let mixed_session = QueryClassifier::classify(EngineKind::MySql, "SELECT 1; USE other_db;");
    assert_eq!(mixed_session.kind, StatementKind::SessionSwitch);
}

#[test]
fn unparseable_or_empty_sql_classifies_conservatively_as_unknown() {
    let garbage = QueryClassifier::classify(EngineKind::Postgres, "DEFINITELY NOT SQL ;;;");
    assert_eq!(garbage.kind, StatementKind::Unknown);
    assert_eq!(garbage.statement_count, 0);

    let empty = QueryClassifier::classify(EngineKind::Sqlite, "   ;  \n  ");
    assert_eq!(empty.kind, StatementKind::Unknown);
    assert_eq!(empty.statement_count, 0);

    let comment_only = QueryClassifier::classify(EngineKind::MySql, "-- just a comment");
    assert_eq!(comment_only.kind, StatementKind::Unknown);
}

#[tokio::test]
async fn approval_manager_approves_edits_rejects_and_times_out() {
    let manager = ApprovalManager::new();
    let mut events = manager.subscribe();
    let wt_a = WorktreeKey::new("conn-1", "db_a");
    let wt_b = WorktreeKey::new("conn-1", "db_b");

    let preview = ApprovalPreview::new(
        "SELECT count(*) FROM orders WHERE id = 1",
        QueryResult {
            columns: vec![ColumnInfo {
                name: "count".into(),
                data_type: "bigint".into(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
            }],
            rows: vec![vec![Value::Int(1)]],
            rows_affected: 0,
            execution_time_ms: 2,
            truncated: false,
            total_count: Some(1),
        },
    );

    // 1. Submit and Approve
    let req1 = ApprovalRequest::new(
        wt_a.clone(),
        EngineKind::Postgres,
        "claude",
        "DELETE FROM orders WHERE id = 1",
        StatementKind::Write,
        "remove cancelled test order",
    )
    .with_preview(preview);
    let (id1, rx1) = manager.submit(req1.clone()).await;

    let pending_a = manager.pending_for_worktree(&wt_a).await;
    assert_eq!(pending_a.len(), 1);
    assert_eq!(pending_a[0].id, id1);
    assert_eq!(pending_a[0].preview.as_ref().unwrap().result.rows.len(), 1);
    assert!(manager.pending_for_worktree(&wt_b).await.is_empty());
    assert_eq!(manager.all_pending().await.len(), 1);

    match events.recv().await.unwrap() {
        ApprovalEvent::Requested(r) => assert_eq!(r.id, id1),
        other => panic!("expected Requested event, got {other:?}"),
    }

    manager
        .decide(&id1, ApprovalDecision::Approve)
        .await
        .unwrap();
    let status1 = manager
        .wait_for_decision(&id1, rx1, Duration::from_secs(1))
        .await;
    assert_eq!(status1, ApprovalStatus::Approved);
    assert!(manager.pending_for_worktree(&wt_a).await.is_empty());

    match events.recv().await.unwrap() {
        ApprovalEvent::Resolved {
            request_id, status, ..
        } => {
            assert_eq!(request_id, id1);
            assert_eq!(status, ApprovalStatus::Approved);
        }
        other => panic!("expected Resolved event, got {other:?}"),
    }

    // 2. EditAndApprove
    let req2 = ApprovalRequest::new(
        wt_a.clone(),
        EngineKind::Postgres,
        "codex",
        "DELETE FROM orders",
        StatementKind::Write,
        "clear stale orders",
    );
    let (id2, rx2) = manager.submit(req2).await;
    manager
        .decide(
            &id2,
            ApprovalDecision::EditAndApprove {
                statement: "DELETE FROM orders WHERE status = 'stale'".into(),
            },
        )
        .await
        .unwrap();
    let status2 = manager
        .wait_for_decision(&id2, rx2, Duration::from_secs(1))
        .await;
    assert_eq!(
        status2,
        ApprovalStatus::EditedAndApproved {
            statement: "DELETE FROM orders WHERE status = 'stale'".into(),
        }
    );
    assert!(manager.all_pending().await.is_empty());

    // 3. Reject with note
    let req3 = ApprovalRequest::new(
        wt_a.clone(),
        EngineKind::Postgres,
        "claude",
        "DROP TABLE orders",
        StatementKind::Ddl,
        "reset table",
    );
    let (id3, rx3) = manager.submit(req3).await;
    manager
        .decide(
            &id3,
            ApprovalDecision::Reject {
                note: Some("too broad".into()),
            },
        )
        .await
        .unwrap();
    let status3 = manager
        .wait_for_decision(&id3, rx3, Duration::from_secs(1))
        .await;
    assert_eq!(
        status3,
        ApprovalStatus::Rejected {
            note: Some("too broad".into()),
        }
    );
    assert!(manager.all_pending().await.is_empty());

    // 4. Timeout auto-removes from pending
    let req4 = ApprovalRequest::new(
        wt_a.clone(),
        EngineKind::Postgres,
        "claude",
        "UPDATE orders SET total = 0",
        StatementKind::Write,
        "zero out",
    );
    let (id4, rx4) = manager.submit(req4).await;
    let status4 = manager
        .wait_for_decision(&id4, rx4, Duration::from_millis(20))
        .await;
    assert_eq!(status4, ApprovalStatus::TimedOut);
    assert!(manager.all_pending().await.is_empty());
    assert!(
        manager
            .decide(&id4, ApprovalDecision::Approve)
            .await
            .is_err()
    );

    // 5. Cancel removes pending request cleanly on disconnect
    let req5 = ApprovalRequest::new(
        wt_a.clone(),
        EngineKind::Postgres,
        "claude",
        "UPDATE orders SET total = 1",
        StatementKind::Write,
        "disconnect case",
    );
    let (id5, rx5) = manager.submit(req5).await;
    drop(rx5);
    assert!(manager.cancel(&id5).await);
    assert!(!manager.cancel(&id5).await);
    assert!(manager.all_pending().await.is_empty());
}
