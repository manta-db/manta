//! Bridge → UI wiring without a window: `UiEvent`s and `ApprovalEvent`s applied to the
//! workspace model, and the approval card's status line.

use manta_app::state::{
    APPROVALS_EMPTY_TEXT, RightDockState, SQL_MAX_H, SQL_MIN_H, TabKind, WorkspaceState,
    approval_strip_text, card_status, notification_body, sql_block_height, waiting_count,
};
use manta_core::approval::{ApprovalEvent, ApprovalPreview, ApprovalRecord, ApprovalRequest, ApprovalState};
use manta_core::classifier::StatementKind;
use manta_core::connection::{EngineKind, WorktreeKey};
use manta_core::driver::{DataModel, QueryResult, Value};
use manta_core::ipc::UiEvent;

const NOW: u64 = 1_000_000_000;

fn db(name: &str) -> WorktreeKey {
    WorktreeKey::new("conn-1", name)
}

fn tabular(_connection_id: &str) -> DataModel {
    DataModel::Tabular
}

fn record(id: &str, key: &WorktreeKey, session: &str, state: ApprovalState) -> ApprovalRecord {
    let mut request = ApprovalRequest::new(
        key.clone(),
        session,
        EngineKind::Postgres,
        "Claude Code",
        "UPDATE users SET name='Z' WHERE id=1",
        StatementKind::Write,
        "rename user 1",
    );
    request.id = id.into();
    request.created_at_ms = NOW;
    ApprovalRecord {
        request,
        state,
        expires_at_ms: NOW + 30 * 60 * 1000,
        active_waiters: 0,
        waiting_since_ms: None,
    }
}

fn changed(r: &ApprovalRecord) -> ApprovalEvent {
    ApprovalEvent::Changed(r.clone())
}

fn executed(rows: u64) -> ApprovalState {
    ApprovalState::Executed {
        result: QueryResult {
            rows_affected: rows,
            ..Default::default()
        },
    }
}

#[test]
fn open_query_result_tab_targets_worktree() {
    let (a, b) = (db("a"), db("b"));
    let mut ws = WorkspaceState::default();
    ws.select_worktree(a.clone());
    let result = QueryResult {
        rows: vec![vec![Value::Int(1)]],
        ..Default::default()
    };

    ws.apply_ui_event(UiEvent::OpenQueryResultTab {
        worktree: b.clone(),
        title: "SELECT 1".into(),
        result: result.clone(),
        agent_session_id: None,
    }, tabular);

    assert!(
        ws.worktree(&a).unwrap().tabs.is_empty(),
        "active db untouched"
    );
    assert_eq!(ws.active_worktree_key(), Some(&a), "selection unchanged");
    let wt = ws.worktree(&b).expect("target worktree created");
    assert_eq!(wt.tabs.len(), 1);
    let tab = &wt.tabs[0];
    assert_eq!(
        tab.kind,
        TabKind::Result {
            title: "SELECT 1".into()
        }
    );
    assert_eq!(wt.active_tab(), Some(tab.id), "an empty worktree's first tab is active");
    assert_eq!(wt.results.get(&tab.id), Some(&result));

    // Closing the tab drops its rows.
    let id = tab.id;
    ws.worktree_mut(&b).close_tab(id);
    assert!(ws.worktree(&b).unwrap().results.is_empty());
}

#[test]
fn open_object_tab_reuses_existing() {
    let a = db("a");
    let mut ws = WorkspaceState::default();
    ws.select_worktree(a.clone());
    let users = ws.worktree_mut(&a).open_tab(TabKind::Table {
        object: "public.users".into(),
        jump: None,
    });
    let query = ws.worktree_mut(&a).open_tab(TabKind::Query {
        draft: String::new(),
        saved: None,
        file: None,
    });
    assert_eq!(ws.worktree(&a).unwrap().active_tab(), Some(query));

    ws.apply_ui_event(UiEvent::OpenObjectTab {
        worktree: a.clone(),
        object: "public.users".into(),
        agent_session_id: None,
    }, tabular);
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(wt.tabs.len(), 2, "no duplicate Table tab");
    assert_eq!(wt.active_tab(), Some(query), "an agent open never moves focus");
    assert_ne!(wt.layouts().layout_of(users), wt.layouts().active());

    ws.apply_ui_event(UiEvent::OpenObjectTab {
        worktree: a.clone(),
        object: "public.orders".into(),
        agent_session_id: None,
    }, tabular);
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(wt.tabs.len(), 3);
    assert_eq!(
        wt.tabs.last().unwrap().kind,
        TabKind::Table {
            object: "public.orders".into(),
            jump: None,
        }
    );
    assert_eq!(wt.layouts().tabs().len(), 3, "a new background tab");
    assert_eq!(wt.active_tab(), Some(query));
}

#[test]
fn approval_events_update_badges_and_cards() {
    let (a, b) = (db("a"), db("b"));
    let mut ws = WorkspaceState::default();
    ws.select_worktree(a.clone());

    let pending = record("ap-1", &b, "s1", ApprovalState::Pending);
    assert!(ws.apply_approval_event(changed(&pending), NOW), "new card");
    assert_eq!(
        ws.worktree(&b).unwrap().pending_approvals,
        vec![pending.clone()]
    );
    assert!(ws.worktree(&a).unwrap().pending_approvals.is_empty());
    assert_eq!(ws.badge_count(&b), 1, "inactive worktree gets a badge");
    assert_eq!(ws.badge_count(&a), 0);
    assert_eq!(ws.connection_badge_count("conn-1"), 1);
    assert_eq!(ws.connection_badge_count("conn-2"), 0);

    // A waiter-count change updates the card in place and is not a new card.
    let mut waiting = pending.clone();
    waiting.active_waiters = 1;
    waiting.waiting_since_ms = Some(NOW);
    assert!(!ws.apply_approval_event(changed(&waiting), NOW));
    assert_eq!(ws.worktree(&b).unwrap().pending_approvals, vec![waiting]);

    // The active worktree shows its cards instead of a badge.
    ws.select_worktree(b.clone());
    assert_eq!(ws.badge_count(&b), 0);
    assert_eq!(ws.connection_badge_count("conn-1"), 0);
    ws.select_worktree(a.clone());

    // Executing keeps the card (not counted as pending), with the statement that runs.
    let running = record(
        "ap-1",
        &b,
        "s1",
        ApprovalState::Executing {
            statement: "UPDATE users SET name='Y' WHERE id=1".into(),
            edited: true,
        },
    );
    assert!(!ws.apply_approval_event(changed(&running), NOW));
    assert_eq!(ws.worktree(&b).unwrap().pending_approvals.len(), 1);
    assert_eq!(ws.badge_count(&b), 0);

    // The audit line of an approved statement does not add a second history entry.
    ws.apply_ui_event(UiEvent::AuditLogged {
        worktree: b.clone(),
        agent_session_id: "s1".into(),
        statement: "UPDATE users SET name='Y' WHERE id=1".into(),
        outcome: "executed".into(),
    }, tabular);
    assert!(ws.worktree(&b).unwrap().session_history.is_empty());

    let done = record("ap-1", &b, "s1", executed(1));
    assert!(!ws.apply_approval_event(changed(&done), NOW));
    let wt = ws.worktree(&b).unwrap();
    assert!(wt.pending_approvals.is_empty());
    assert_eq!(wt.session_history.len(), 1);
    let entry = &wt.session_history[0];
    assert_eq!(entry.approval_id.as_deref(), Some("ap-1"));
    assert_eq!(entry.statement, "UPDATE users SET name='Y' WHERE id=1");
    assert_eq!(entry.outcome, "✓ 1 row affected");
    // The result stays on the card briefly, then only history remains.
    assert_eq!(wt.finished_cards.len(), 1);
    assert_eq!(wt.cards().count(), 1);

    // A repeated terminal event (e.g. the last waiter leaving) changes nothing.
    assert!(!ws.apply_approval_event(changed(&done), NOW + 10));
    assert_eq!(ws.worktree(&b).unwrap().session_history.len(), 1);
    assert_eq!(ws.worktree(&b).unwrap().finished_cards.len(), 1);

    ws.prune_finished(NOW + 2_000);
    assert_eq!(ws.worktree(&b).unwrap().finished_cards.len(), 1);
    ws.prune_finished(NOW + 3_000);
    assert!(ws.worktree(&b).unwrap().finished_cards.is_empty());
    assert_eq!(ws.worktree(&b).unwrap().session_history.len(), 1);

    // An expired card stays (faded) until dismissed.
    let expired = record("ap-2", &b, "s1", ApprovalState::Pending);
    ws.apply_approval_event(changed(&expired), NOW);
    let expired = record("ap-2", &b, "s1", ApprovalState::Expired);
    ws.apply_approval_event(changed(&expired), NOW);
    ws.prune_finished(NOW + 60_000);
    assert_eq!(ws.worktree(&b).unwrap().finished_cards.len(), 1);
    ws.worktree_mut(&b).dismiss_card("ap-2");
    assert!(ws.worktree(&b).unwrap().finished_cards.is_empty());
    assert_eq!(
        ws.worktree(&b).unwrap().session_history[1].outcome,
        "Expired"
    );

    // Writes of auto-approved sessions only arrive as audit lines.
    ws.apply_ui_event(UiEvent::AuditLogged {
        worktree: b.clone(),
        agent_session_id: "s2".into(),
        statement: "DELETE FROM t".into(),
        outcome: "executed".into(),
    }, tabular);
    let last = ws.worktree(&b).unwrap().session_history.last().unwrap();
    assert_eq!(last.approval_id, None);
    assert_eq!(last.statement, "DELETE FROM t");
    assert_eq!(last.outcome, "executed");
}

#[test]
fn closed_session_audit_clears_executing_card() {
    for outcome in [
        "executed (session closed)",
        "failed: driver error: boom (session closed)",
    ] {
        let a = db("a");
        let mut ws = WorkspaceState::default();
        let running = record(
            "ap-1",
            &a,
            "s1",
            ApprovalState::Executing {
                statement: "UPDATE t SET x=1".into(),
                edited: false,
            },
        );
        ws.apply_approval_event(changed(&running), NOW);
        ws.apply_ui_event(UiEvent::AuditLogged {
            worktree: a.clone(),
            agent_session_id: "s1".into(),
            statement: "UPDATE t SET x=1".into(),
            outcome: outcome.into(),
        }, tabular);
        let wt = ws.worktree(&a).unwrap();
        assert!(wt.pending_approvals.is_empty());
        assert_eq!(wt.session_history.len(), 1);
        assert_eq!(wt.session_history[0].outcome, outcome);
    }
}

#[test]
fn resync_replaces_pending_cards() {
    let (a, b) = (db("a"), db("b"));
    let mut ws = WorkspaceState::default();
    ws.apply_approval_event(
        changed(&record("old", &a, "s1", ApprovalState::Pending)),
        NOW,
    );
    let fresh = record("new", &b, "s1", ApprovalState::Pending);
    ws.resync_approvals(vec![fresh.clone()]);
    assert!(ws.worktree(&a).unwrap().pending_approvals.is_empty());
    assert_eq!(ws.worktree(&b).unwrap().pending_approvals, vec![fresh]);
}

#[test]
fn card_status_text() {
    let key = db("a");
    let mut r = record("ap-1", &key, "s1", ApprovalState::Pending);
    assert_eq!(card_status(&r, NOW), "Agent paused · Expires in 30:00");

    r.active_waiters = 1;
    r.waiting_since_ms = Some(NOW);
    assert_eq!(card_status(&r, NOW), "Agent waiting · 90s");
    assert_eq!(card_status(&r, NOW + 45_500), "Agent waiting · 45s");
    assert_eq!(card_status(&r, NOW + 200_000), "Agent waiting · 0s");
    // Without a start time the window counts from the request.
    r.waiting_since_ms = None;
    assert_eq!(card_status(&r, NOW + 30_000), "Agent waiting · 60s");
    // The countdown follows the wait the agent actually asked for (clamped by the bridge).
    r.request.wait_secs = 20;
    r.waiting_since_ms = Some(NOW);
    assert_eq!(card_status(&r, NOW + 5_000), "Agent waiting · 15s");

    r.state = ApprovalState::Expired;
    assert_eq!(card_status(&r, NOW), "Expired");
    r.state = executed(3);
    assert_eq!(card_status(&r, NOW), "✓ 3 rows affected");
    r.state = executed(1);
    assert_eq!(card_status(&r, NOW), "✓ 1 row affected");
}

#[test]
fn classify_approval_risk_handles_verbs_comments_ctes_nosql_and_prod() {
    use manta_app::state::classify_approval_risk;
    use manta_core::connection::EnvTag;

    let key = db("a");
    let mk = |sql: &str, kind: StatementKind| {
        let mut r = record("ap", &key, "s1", ApprovalState::Pending).request;
        r.statement = sql.into();
        r.statement_kind = kind;
        r
    };

    // Routine local write
    let r = classify_approval_risk(
        &mk("UPDATE users SET a=1", StatementKind::Write),
        EnvTag::Local,
    );
    assert!(!r.high_risk && !r.is_prod && !r.destructive);
    assert_eq!(r.verb, "UPDATE");
    assert_eq!(r.title(), "Approval required");
    assert_eq!(r.approve_label(), "Approve & Run");

    // Non-destructive write on Prod
    let r = classify_approval_risk(
        &mk("INSERT INTO t VALUES (1)", StatementKind::Write),
        EnvTag::Prod,
    );
    assert!(r.high_risk && r.is_prod && !r.destructive);
    assert_eq!(r.verb, "INSERT");
    assert_eq!(r.title(), "Write approval on Production");
    assert_eq!(r.approve_label(), "Approve & Run on PROD");

    // Destructive write off-Prod
    let r = classify_approval_risk(
        &mk("DELETE FROM users WHERE id=1", StatementKind::Write),
        EnvTag::Staging,
    );
    assert!(r.high_risk && !r.is_prod && r.destructive);
    assert_eq!(r.verb, "DELETE");
    assert_eq!(r.title(), "Destructive write approval");
    assert_eq!(r.approve_label(), "Approve & Run");

    // Destructive on Prod
    let r = classify_approval_risk(
        &mk("DROP TABLE sessions", StatementKind::Ddl),
        EnvTag::Prod,
    );
    assert!(r.high_risk && r.is_prod && r.destructive);
    assert_eq!(r.verb, "DROP");
    assert_eq!(r.title(), "Destructive write on Production");
    assert_eq!(r.approve_label(), "Approve & Run on PROD");

    // Review Focus #1: comments, CTEs, Mongo, Redis
    for (sql, kind, expected_verb) in [
        ("-- clean old rows\nDELETE FROM logs", StatementKind::Write, "DELETE"),
        ("/* urgent */ TRUNCATE TABLE cache", StatementKind::Ddl, "TRUNCATE"),
        (
            "WITH old AS (SELECT id FROM t) DELETE FROM t WHERE id IN (SELECT id FROM old)",
            StatementKind::Write,
            "DELETE",
        ),
        ("db.users.deleteMany({ active: false })", StatementKind::Write, "DELETE"),
        ("db.dropDatabase()", StatementKind::Ddl, "DROP"),
        ("FLUSHALL", StatementKind::Write, "FLUSHALL"),
        ("DEL session:42", StatementKind::Write, "DEL"),
    ] {
        let risk = classify_approval_risk(&mk(sql, kind), EnvTag::Local);
        assert!(risk.high_risk && risk.destructive, "{sql}");
        assert_eq!(risk.verb, expected_verb, "{sql}");
    }
}

#[test]
fn docked_sql_height_fits_single_line_and_caps_tall_statements() {
    use manta_app::state::{DOCKED_SQL_MAX_H, DOCKED_SQL_MIN_H, docked_sql_height};
    let short = docked_sql_height("UPDATE users SET name='x' WHERE id=1", 13.0);
    assert!(short >= DOCKED_SQL_MIN_H && short <= 46.0, "short={short}");
    let tall = docked_sql_height(&"UPDATE t SET a = 1;\n".repeat(30), 13.0);
    assert_eq!(tall, DOCKED_SQL_MAX_H);
}

#[test]
fn docked_preview_height_fits_rows_and_caps() {
    use manta_app::state::{DOCKED_PREVIEW_MAX_H, docked_preview_height};
    // header + rows + 16px scrollbar row + 2px border
    assert_eq!(docked_preview_height(1, 30., 32.), 80.);
    assert_eq!(docked_preview_height(2, 30., 32.), 112.);
    assert_eq!(docked_preview_height(0, 30., 32.), 80.);
    assert_eq!(docked_preview_height(50, 30., 32.), DOCKED_PREVIEW_MAX_H);
}

#[test]
fn docked_preview_label_counts_rows_and_marks_truncation() {
    use manta_app::state::docked_preview_label;
    assert_eq!(docked_preview_label(1, false), "Preview · 1 row");
    assert_eq!(docked_preview_label(2, false), "Preview · 2 rows");
    assert_eq!(docked_preview_label(50, true), "Preview · 50+ rows");
}

#[test]
fn approval_sheet_pager_collapse_and_stale_fallback() {
    use manta_app::state::ApprovalSheetUiState;
    use std::collections::HashSet;

    let key = db("a");
    let p1 = record("p1", &key, "s1", ApprovalState::Pending);
    let p2 = record("p2", &key, "s1", ApprovalState::Pending);
    let exp = record("exp", &key, "s1", ApprovalState::Expired);
    let all = [&p1, &p2, &exp];

    let mut ui = ApprovalSheetUiState::default();
    // Review Focus #2: active_for_session skips Expired when pending exists.
    let (cur, idx, total) = ui.active_for_session("s1", &all).unwrap();
    assert_eq!((cur.request.id.as_str(), idx, total), ("p1", 0, 2));

    // Step forward and wrap around.
    ui.step_session("s1", &all, 1);
    assert_eq!(ui.active_for_session("s1", &all).unwrap().0.request.id, "p2");
    ui.step_session("s1", &all, 1);
    assert_eq!(ui.active_for_session("s1", &all).unwrap().0.request.id, "p1");
    ui.step_session("s1", &all, -1);
    assert_eq!(ui.active_for_session("s1", &all).unwrap().0.request.id, "p2");

    // Review Focus #3: selected "p2" removed after decision/resync -> falls back to "p1" (idx 0).
    let after = [&p1, &exp];
    let (cur, idx, total) = ui.active_for_session("s1", &after).unwrap();
    assert_eq!((cur.request.id.as_str(), idx, total), ("p1", 0, 1));

    // Collapse toggle and auto-expand when a new pending arrives.
    ui.toggle_collapsed("s1");
    assert!(ui.is_collapsed("s1"));
    ui.on_new_pending("s1");
    assert!(!ui.is_collapsed("s1"));

    // select_approval expands collapsed session and pins the chosen approval.
    ui.set_collapsed("s1", true);
    ui.select_approval("s1", "p2".into());
    assert!(!ui.is_collapsed("s1"));
    assert_eq!(ui.active_for_session("s1", &all).unwrap().0.request.id, "p2");

    // prune drops stale session/approval state.
    ui.set_collapsed("gone-session", true);
    ui.dismiss_toast(["gone-ap".to_string(), "p1".to_string()]);
    ui.prune(&HashSet::from(["p1"]), &HashSet::from(["s1"]));
    assert!(!ui.is_collapsed("gone-session"));
}

#[test]
fn single_paint_partition_and_offscreen_toast_rules() {
    use manta_app::state::{
        ApprovalSheetUiState, active_docked_card_ids, is_docked_session, select_offscreen_toast,
    };
    use manta_core::connection::EnvTag;
    use std::collections::HashSet;

    let key = db("a");
    let s1_a = record("s1-a", &key, "s1", ApprovalState::Pending);
    let s1_b = record("s1-b", &key, "s1", ApprovalState::Pending);
    let mut mcp = record("mcp-1", &key, "ext-mcp", ApprovalState::Pending);
    mcp.request.statement = "DELETE FROM orders".into();
    let ordered = [&s1_a, &s1_b, &mcp];
    let docked: HashSet<String> = ["s1".to_string()].into();

    assert!(is_docked_session("s1", &docked));
    assert!(!is_docked_session("ext-mcp", &docked));

    let mut ui = ApprovalSheetUiState::default();
    // Only the active card of expanded docked session s1 is painted in the sheet.
    assert_eq!(
        active_docked_card_ids(&ordered, &docked, &ui),
        HashSet::from(["s1-a".to_string()])
    );

    // Review Focus #5: collapsing s1 paints 0 docked card entities, yet s1 stays excluded from off-tab toast.
    ui.set_collapsed("s1", true);
    assert!(active_docked_card_ids(&ordered, &docked, &ui).is_empty());
    let toast = select_offscreen_toast(&ordered, &docked, false, &ui, |_| EnvTag::Local).unwrap();
    assert_eq!(toast.primary.request.id, "mcp-1");
    assert_eq!(toast.extra_count, 0);
    assert!(toast.any_high_risk);

    // Hidden while RightDock::Approvals is open.
    assert!(select_offscreen_toast(&ordered, &docked, true, &ui, |_| EnvTag::Local).is_none());

    // Review Focus #4: dismiss silences current IDs, but a new off-screen approval brings toast back.
    ui.dismiss_toast(toast.all_ids);
    assert!(select_offscreen_toast(&ordered, &docked, false, &ui, |_| EnvTag::Local).is_none());

    let mcp2 = record("mcp-2", &key, "ext-mcp", ApprovalState::Pending);
    let ordered2 = [&s1_a, &s1_b, &mcp, &mcp2];
    let toast2 = select_offscreen_toast(&ordered2, &docked, false, &ui, |_| EnvTag::Local).unwrap();
    assert_eq!(toast2.primary.request.id, "mcp-2");
    assert_eq!(toast2.extra_count, 1);
}

#[test]
fn classify_approval_risk_detects_writable_cte_delete_inside_select_and_insert() {
    use manta_app::state::classify_approval_risk;
    use manta_core::connection::EnvTag;

    let key = db("a");
    let mk = |sql: &str| {
        let mut r = record("ap", &key, "s1", ApprovalState::Pending).request;
        r.statement = sql.into();
        r.statement_kind = StatementKind::Write;
        r
    };

    let del_select = classify_approval_risk(
        &mk("WITH deleted AS (DELETE FROM users WHERE active = false RETURNING *) SELECT * FROM deleted"),
        EnvTag::Local,
    );
    assert!(del_select.high_risk && del_select.destructive);
    assert_eq!(del_select.verb, "DELETE");

    let del_insert = classify_approval_risk(
        &mk("WITH moved AS (DELETE FROM orders WHERE old = true RETURNING *) INSERT INTO archive SELECT * FROM moved"),
        EnvTag::Local,
    );
    assert!(del_insert.high_risk && del_insert.destructive);
    assert_eq!(del_insert.verb, "DELETE");

    let upd_select = classify_approval_risk(
        &mk("WITH updated AS (UPDATE users SET seen = true RETURNING id) SELECT * FROM updated"),
        EnvTag::Local,
    );
    assert!(!upd_select.high_risk && !upd_select.destructive);
    assert_eq!(upd_select.verb, "UPDATE");
}

#[test]
fn docked_sheet_max_height_respects_short_panes_and_caps_tall_panes() {
    use manta_app::state::docked_sheet_max_height;
    assert_eq!(docked_sheet_max_height(800.0), 300.0);
    assert_eq!(docked_sheet_max_height(400.0), 220.0);
    assert_eq!(docked_sheet_max_height(200.0), 140.0);
}

#[test]
fn notification_never_shows_sql() {
    let r = record("ap-1", &db("shop"), "s1", ApprovalState::Pending);
    let body = notification_body(&r, "demo");
    assert!(body.contains("Claude Code"));
    assert!(body.contains("demo/shop"));
    assert!(body.contains("write"));
    assert!(!body.contains("UPDATE"));
    assert!(!body.contains("users"));
    assert!(!body.contains("rename"));
}

fn agent_tab(session: &str) -> TabKind {
    TabKind::Agent {
        agent_session_id: session.into(),
    }
}

fn result_event(key: &WorktreeKey) -> UiEvent {
    UiEvent::OpenQueryResultTab {
        worktree: key.clone(),
        title: "SELECT 1".into(),
        result: QueryResult::default(),
        agent_session_id: None,
    }
}

fn open_object_event(key: &WorktreeKey, object: &str) -> UiEvent {
    UiEvent::OpenObjectTab {
        worktree: key.clone(),
        object: object.into(),
        agent_session_id: None,
    }
}

fn shown(ws: &WorkspaceState, key: &WorktreeKey) -> Vec<manta_app::state::TabId> {
    ws.worktree(key).unwrap().shown_tabs()
}

#[test]
fn agent_opened_tab_goes_to_a_background_tab_without_focus() {
    use manta_app::state::SplitSide;
    let a = db("a");
    let mut ws = WorkspaceState::default();
    let wt = ws.worktree_mut(&a);
    let users = wt.open_object("users".into());
    let agent = wt.open_tab_beside(users, agent_tab("s1"), SplitSide::Right);
    let other = wt.open_tab(TabKind::Query {
        draft: String::new(),
        saved: None,
        file: None,
    });
    wt.activate_tab(agent);
    let active = wt.layouts().active();

    ws.apply_ui_event(result_event(&a), tabular);
    ws.apply_ui_event(open_object_event(&a, "orders"), tabular);
    let wt = ws.worktree(&a).unwrap();
    let n = wt.tabs.len();
    let (result, orders) = (wt.tabs[n - 2].id, wt.tabs[n - 1].id);
    assert_eq!(wt.layouts().active(), active, "the active tab stays");
    assert_eq!(wt.active_tab(), Some(agent), "focus stays");
    assert_eq!(shown(&ws, &a), vec![users, agent]);
    let layouts = wt.layouts();
    let panes: Vec<_> = layouts.tabs().iter().map(|l| layouts.panes(l.id)).collect();
    assert_eq!(
        panes,
        vec![vec![users, agent], vec![other], vec![result], vec![orders]],
        "each opens as a new tab at the end"
    );
}

#[test]
fn agent_opened_tab_in_an_empty_worktree_becomes_active() {
    let a = db("a");
    let mut ws = WorkspaceState::default();
    ws.apply_ui_event(open_object_event(&a, "orders"), tabular);
    let wt = ws.worktree(&a).unwrap();
    let orders = wt.tabs[0].id;
    assert_eq!(wt.layouts().tabs().len(), 1);
    assert_eq!(wt.shown_tabs(), vec![orders]);
    assert_eq!(wt.active_tab(), Some(orders));
}

/// Review Focus 5: an agent re-opening a table that is already open changes nothing, even
/// when the table's tab is in the background.
#[test]
fn agent_reopening_an_open_table_changes_nothing() {
    let a = db("a");
    let mut ws = WorkspaceState::default();
    let wt = ws.worktree_mut(&a);
    wt.open_object("orders".into());
    let agent = wt.open_tab(agent_tab("s1"));
    let before = ws.worktree(&a).unwrap().clone();
    ws.apply_ui_event(open_object_event(&a, "orders"), tabular);
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(wt, &before);
    assert_eq!(wt.shown_tabs(), vec![agent]);
}

#[test]
fn card_buttons_single_shot_state() {
    use manta_app::state::card_actions_enabled;
    // Only an undecided card with no decision in flight takes input.
    assert!(card_actions_enabled(false, &ApprovalState::Pending));
    // One decision sent: every control is disabled until the new state arrives.
    assert!(!card_actions_enabled(true, &ApprovalState::Pending));
    let others = [
        ApprovalState::Executing {
            statement: "UPDATE users SET name='Z' WHERE id=1".into(),
            edited: false,
        },
        executed(1),
        ApprovalState::Failed {
            error: "boom".into(),
        },
        ApprovalState::Rejected { note: None },
        ApprovalState::Expired,
        ApprovalState::Cancelled,
    ];
    for state in others {
        for busy in [false, true] {
            assert!(!card_actions_enabled(busy, &state), "{state:?} busy={busy}");
        }
    }
}

#[test]
fn drawer_counts_and_empty_text() {
    let key = db("a");
    let cards = [
        record("p1", &key, "s1", ApprovalState::Pending),
        record("p2", &key, "s2", ApprovalState::Pending),
        record("done", &key, "s1", executed(1)),
        record("gone", &key, "s1", ApprovalState::Expired),
    ];
    // Finished cards still on show are not waiting, as on the title-bar badge.
    assert_eq!(waiting_count(&cards), 2);
    assert_eq!(waiting_count(&cards[2..]), 0);
    assert_eq!(APPROVALS_EMPTY_TEXT, "No approvals waiting");
}

#[test]
fn sql_block_height_shows_wrapped_rows() {
    for font in [13.0_f32, 14.0] {
        let row = font * 1.5;
        // A short statement keeps Phase 1's height.
        assert_eq!(
            sql_block_height("DELETE FROM t WHERE id = 1", font),
            SQL_MIN_H
        );
        assert_eq!(sql_block_height("", font), SQL_MIN_H);
        // A long one-line UPDATE soft-wraps: its rows are shown, not one row in a scroll box.
        let long = format!(
            "UPDATE orders SET status = 'paid', note = '{}' WHERE id = 1",
            "x".repeat(150)
        );
        let h = sql_block_height(&long, font);
        assert!(h > SQL_MIN_H && h >= 5. * row, "{font}: {h}");
        assert!(h <= SQL_MAX_H, "{font}: {h}");
        // A long statement stops at the cap and scrolls.
        let many = "SELECT 1;\n".repeat(40);
        assert_eq!(sql_block_height(&many, font), SQL_MAX_H);
    }
}

#[test]
fn approval_arrival_leaves_the_right_dock_alone() {
    let active = db("a");
    let mut ws = WorkspaceState::default();
    ws.select_worktree(active.clone());
    let dock = RightDockState::default();
    let before = dock.clone();

    let req = record("apr-1", &active, "sess-1", ApprovalState::Pending);
    assert!(ws.apply_approval_event(changed(&req), NOW));
    assert_eq!(dock, before);

    let mut update = req.clone();
    update.active_waiters = 1;
    assert!(!ws.apply_approval_event(changed(&update), NOW + 1));
    assert_eq!(dock, before);
}

#[test]
fn ordered_cards_lists_active_worktree_first_then_others_sorted() {
    let keys = [
        WorktreeKey::new("c2", "db"),
        WorktreeKey::new("c1", "b"),
        WorktreeKey::new("c1", "a"),
    ];
    let mut ws = WorkspaceState::default();
    for (i, k) in keys.iter().enumerate() {
        let r = record(&format!("apr-{i}"), k, "s", ApprovalState::Pending);
        ws.apply_approval_event(changed(&r), NOW);
    }
    ws.select_worktree(keys[0].clone());
    let order: Vec<_> = ws
        .ordered_cards()
        .iter()
        .map(|r| r.request.worktree.clone())
        .collect();
    assert_eq!(order, vec![keys[0].clone(), keys[2].clone(), keys[1].clone()]);
}

#[test]
fn approval_strip_text_summarises_statement_and_preview_rows() {
    let key = db("a");
    let mut req = record("apr", &key, "s", ApprovalState::Pending).request;
    req.statement = "\n UPDATE orders o\n  SET user_id = 1".into();
    assert_eq!(approval_strip_text(&req), "UPDATE orders o");
    req.preview = Some(ApprovalPreview::new(
        "SELECT 1",
        QueryResult {
            rows: vec![vec![]; 1203],
            ..Default::default()
        },
    ));
    assert_eq!(approval_strip_text(&req), "UPDATE orders o · 1203 rows");

    req.preview = None;
    req.statement = "x".repeat(100);
    let s = approval_strip_text(&req);
    assert_eq!(s.chars().count(), 72);
    assert!(s.ends_with('…'));
}

#[test]
fn review_target_index_follows_ordered_cards() {
    let (a, b) = (db("a"), db("b"));
    let mut ws = WorkspaceState::default();
    for (id, k) in [("apr-a", &a), ("apr-b", &b)] {
        ws.apply_approval_event(changed(&record(id, k, "s", ApprovalState::Pending)), NOW);
    }
    ws.select_worktree(a);
    assert_eq!(ws.review_target_index("apr-a"), Some(0));
    assert_eq!(ws.review_target_index("apr-b"), Some(1));
    assert_eq!(ws.review_target_index("missing"), None);
}

#[test]
fn review_target_index_is_none_once_decided() {
    let a = db("a");
    let mut ws = WorkspaceState::default();
    ws.apply_approval_event(changed(&record("apr-a", &a, "s", ApprovalState::Pending)), NOW);
    ws.apply_approval_event(changed(&record("apr-a", &a, "s", executed(1))), NOW + 1);
    assert_eq!(ws.review_target_index("apr-a"), None);
}

fn agent_open(key: &WorktreeKey, object: &str, session: &str) -> UiEvent {
    UiEvent::OpenObjectTab {
        worktree: key.clone(),
        object: object.into(),
        agent_session_id: Some(session.into()),
    }
}

fn layout_panes(ws: &WorkspaceState, key: &WorktreeKey, pane: manta_app::state::TabId) -> Vec<manta_app::state::TabId> {
    let l = ws.worktree(key).unwrap().layouts();
    l.panes(l.layout_of(pane).unwrap())
}

/// A worktree with a focused `[agent]` layout (session s1) and a second `[other]` layout.
fn agent_setup(key: &WorktreeKey) -> (WorkspaceState, manta_app::state::TabId, manta_app::state::TabId) {
    let mut ws = WorkspaceState::default();
    let wt = ws.worktree_mut(key);
    let agent = wt.open_tab(agent_tab("s1"));
    let other = wt.open_tab(TabKind::Query {
        draft: String::new(),
        saved: None,
        file: None,
    });
    wt.activate_tab(agent);
    (ws, agent, other)
}

fn tab_of(ws: &WorkspaceState, key: &WorktreeKey, object: &str) -> manta_app::state::TabId {
    ws.worktree(key)
        .unwrap()
        .tabs
        .iter()
        .find(|t| matches!(&t.kind, TabKind::Table { object: o, .. } if o == object))
        .unwrap()
        .id
}

#[test]
fn agent_open_splits_right_of_its_agent_without_focus() {
    let a = db("a");
    let (mut ws, agent, _) = agent_setup(&a);
    let active = ws.worktree(&a).unwrap().layouts().active();
    ws.apply_ui_event(agent_open(&a, "orders", "s1"), tabular);
    let orders = tab_of(&ws, &a, "orders");
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(layout_panes(&ws, &a, agent), vec![agent, orders]);
    assert_eq!(wt.layouts().active(), active);
    assert_eq!(wt.active_tab(), Some(agent));
}

#[test]
fn further_agent_opens_stack_in_the_right_column_up_to_three() {
    let a = db("a");
    let (mut ws, agent, _) = agent_setup(&a);
    for o in ["t1", "t2", "t3"] {
        ws.apply_ui_event(agent_open(&a, o, "s1"), tabular);
    }
    let ids: Vec<_> = ["t1", "t2", "t3"].iter().map(|o| tab_of(&ws, &a, o)).collect();
    assert_eq!(layout_panes(&ws, &a, agent), vec![agent, ids[0], ids[1], ids[2]]);
}

#[test]
fn fourth_agent_open_goes_to_a_background_tab_with_overflow_hint() {
    let a = db("a");
    let (mut ws, agent, _) = agent_setup(&a);
    for o in ["t1", "t2", "t3"] {
        ws.apply_ui_event(agent_open(&a, o, "s1"), tabular);
    }
    let wt = ws.worktree(&a).unwrap();
    let (l, active) = (wt.layouts().layout_of(agent).unwrap(), wt.layouts().active());
    let before = wt.layouts().tabs().len();
    ws.apply_ui_event(agent_open(&a, "t4", "s1"), tabular);
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(wt.agent_overflow_count(l), 1);
    assert_eq!(wt.layouts().active(), active);
    assert_eq!(wt.layouts().tabs().len(), before + 1);
    assert_eq!(wt.active_tab(), Some(agent));
}

#[test]
fn activating_the_overflow_tab_clears_the_hint() {
    let a = db("a");
    let (mut ws, agent, _) = agent_setup(&a);
    for o in ["t1", "t2", "t3", "t4"] {
        ws.apply_ui_event(agent_open(&a, o, "s1"), tabular);
    }
    let t4 = tab_of(&ws, &a, "t4");
    let wt = ws.worktree_mut(&a);
    let l = wt.layouts().layout_of(agent).unwrap();
    assert_eq!(wt.agent_overflow_count(l), 1);
    wt.activate_tab(t4);
    assert_eq!(wt.agent_overflow_count(l), 0);
}

#[test]
fn agent_open_of_a_table_already_beside_it_changes_nothing() {
    let a = db("a");
    let (mut ws, _, _) = agent_setup(&a);
    ws.apply_ui_event(agent_open(&a, "orders", "s1"), tabular);
    let before = ws.worktree(&a).unwrap().clone();
    ws.apply_ui_event(agent_open(&a, "orders", "s1"), tabular);
    assert_eq!(ws.worktree(&a).unwrap(), &before);
}

#[test]
fn agent_open_of_a_table_open_in_another_tab_adds_a_pane_beside_the_agent() {
    let a = db("a");
    let (mut ws, agent, _) = agent_setup(&a);
    let orders = ws.worktree_mut(&a).open_object("orders".into());
    ws.worktree_mut(&a).activate_tab(agent);
    ws.apply_ui_event(agent_open(&a, "orders", "s1"), tabular);
    let wt = ws.worktree(&a).unwrap();
    let new = wt.tabs.last().unwrap().id;
    assert_ne!(new, orders);
    assert_eq!(layout_panes(&ws, &a, agent), vec![agent, new]);
}

#[test]
fn agent_open_in_an_inactive_tab_keeps_the_active_tab() {
    let a = db("a");
    let (mut ws, agent, other) = agent_setup(&a);
    ws.worktree_mut(&a).activate_tab(other);
    ws.apply_ui_event(agent_open(&a, "orders", "s1"), tabular);
    let orders = tab_of(&ws, &a, "orders");
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(wt.active_tab(), Some(other));
    assert_eq!(layout_panes(&ws, &a, agent), vec![agent, orders]);
}

#[test]
fn agent_open_without_a_live_agent_pane_falls_back_to_a_background_tab() {
    let a = db("a");
    let (mut ws, agent, _) = agent_setup(&a);
    ws.apply_ui_event(open_object_event(&a, "orders"), tabular);
    ws.apply_ui_event(agent_open(&a, "users", "ghost"), tabular);
    let (orders, users) = (tab_of(&ws, &a, "orders"), tab_of(&ws, &a, "users"));
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(layout_panes(&ws, &a, orders), vec![orders]);
    assert_eq!(layout_panes(&ws, &a, users), vec![users]);
    assert_eq!(wt.active_tab(), Some(agent));
}

#[test]
fn closing_a_companion_frees_its_slot() {
    let a = db("a");
    let (mut ws, agent, _) = agent_setup(&a);
    for o in ["t1", "t2", "t3"] {
        ws.apply_ui_event(agent_open(&a, o, "s1"), tabular);
    }
    let t2 = tab_of(&ws, &a, "t2");
    ws.worktree_mut(&a).close_tab(t2);
    ws.apply_ui_event(agent_open(&a, "t4", "s1"), tabular);
    let t4 = tab_of(&ws, &a, "t4");
    assert!(layout_panes(&ws, &a, agent).contains(&t4));
    let l = ws.worktree(&a).unwrap().layouts().layout_of(agent).unwrap();
    assert_eq!(ws.worktree(&a).unwrap().agent_overflow_count(l), 0);
}

#[test]
fn repeat_agent_open_returns_the_pane_beside_the_agent_not_the_outside_one() {
    let a = db("a");
    let (mut ws, agent, _) = agent_setup(&a);
    ws.worktree_mut(&a).open_object("orders".into());
    ws.worktree_mut(&a).activate_tab(agent);
    ws.apply_ui_event(agent_open(&a, "orders", "s1"), tabular);
    let before = ws.worktree(&a).unwrap().clone();
    let panes = layout_panes(&ws, &a, agent);
    ws.apply_ui_event(agent_open(&a, "orders", "s1"), tabular);
    assert_eq!(ws.worktree(&a).unwrap(), &before);
    assert_eq!(layout_panes(&ws, &a, agent), panes);
}

#[test]
fn emptied_overflow_layout_leaves_no_stale_hint() {
    let a = db("a");
    let (mut ws, agent, other) = agent_setup(&a);
    for o in ["t1", "t2", "t3", "t4"] {
        ws.apply_ui_event(agent_open(&a, o, "s1"), tabular);
    }
    let t4 = tab_of(&ws, &a, "t4");
    let wt = ws.worktree_mut(&a);
    let l = wt.layouts().layout_of(agent).unwrap();
    let other_l = wt.layouts().layout_of(other).unwrap();
    assert!(wt.move_to_layout(t4, other_l));
    assert_eq!(wt.agent_overflow_count(l), 0);
}

#[test]
fn agent_status_event_reaches_tracker() {
    use manta_app::agent_status::{AgentState, HookCoverage, Reported, StatusTracker};
    use manta_core::ipc::ReportedStatus;
    assert_eq!(Reported::from(ReportedStatus::Working), Reported::Working);
    assert_eq!(Reported::from(ReportedStatus::NeedsYou), Reported::NeedsYou);
    assert_eq!(Reported::from(ReportedStatus::Idle), Reported::Idle);
    let mut t = StatusTracker::new(HookCoverage::CLAUDE, 0);
    t.on_hook(ReportedStatus::NeedsYou.into(), 10);
    assert_eq!(t.state(), AgentState::NeedsYou);
}

#[test]
fn apply_ui_event_ignores_agent_status() {
    use manta_core::ipc::ReportedStatus;
    let key = db("a");
    let mut ws = WorktreeStateProbe::new(&key);
    ws.apply(UiEvent::AgentStatus {
        worktree: key.clone(),
        agent_session_id: "s".into(),
        status: ReportedStatus::NeedsYou,
        provider_session_id: None,
    });
    assert_eq!(ws.0.active_worktree_key(), Some(&key));
}

struct WorktreeStateProbe(WorkspaceState);
impl WorktreeStateProbe {
    fn new(key: &WorktreeKey) -> Self {
        let mut ws = WorkspaceState::default();
        ws.select_worktree(key.clone());
        Self(ws)
    }
    fn apply(&mut self, e: UiEvent) {
        self.0.apply_ui_event(e, tabular);
    }
}

#[test]
fn session_pending_count_spans_worktrees() {
    let (a, b) = (db("a"), db("b"));
    let mut ws = WorkspaceState::default();
    for (id, key, session) in [("p1", &a, "s1"), ("p2", &b, "s1"), ("p3", &b, "s2")] {
        let r = record(id, key, session, ApprovalState::Pending);
        ws.apply_approval_event(changed(&r), NOW);
    }
    assert_eq!(ws.session_pending_count("s1"), 2);
    assert_eq!(ws.session_pending_count("s2"), 1);
}

#[test]
fn latest_finished_for_session_picks_newest_any_worktree() {
    let (a, b) = (db("a"), db("b"));
    let mut ws = WorkspaceState::default();
    for (id, key, at) in [("f1", &a, NOW), ("f2", &b, NOW + 5)] {
        let r = record(id, key, "s1", ApprovalState::Pending);
        ws.apply_approval_event(changed(&r), at);
        let r = record(id, key, "s1", executed(1));
        ws.apply_approval_event(changed(&r), at);
    }
    let (key, card) = ws.latest_finished_for_session("s1").unwrap();
    assert_eq!(key, &b);
    assert_eq!(card.record.request.id, "f2");
    assert!(ws.latest_finished_for_session("s2").is_none());
}
