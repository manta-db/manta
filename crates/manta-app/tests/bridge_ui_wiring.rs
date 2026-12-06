//! Bridge → UI wiring without a window: `UiEvent`s and `ApprovalEvent`s applied to the
//! workspace model, and the approval card's status line.

use manta_app::state::{
    RightDockState, RightDockTab, SQL_MAX_H, SQL_MIN_H, TabKind, WorkspaceState, card_status,
    drawer_empty_text, notification_body, sql_block_height, waiting_count,
};
use manta_core::approval::{ApprovalEvent, ApprovalRecord, ApprovalRequest, ApprovalState};
use manta_core::classifier::StatementKind;
use manta_core::connection::{EngineKind, WorktreeKey};
use manta_core::driver::{QueryResult, Value};
use manta_core::ipc::UiEvent;

const NOW: u64 = 1_000_000_000;

fn db(name: &str) -> WorktreeKey {
    WorktreeKey::new("conn-1", name)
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
    });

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
    assert_eq!(wt.active_tab, Some(tab.id));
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
    });
    assert_eq!(ws.worktree(&a).unwrap().active_tab, Some(query));

    ws.apply_ui_event(UiEvent::OpenObjectTab {
        worktree: a.clone(),
        object: "public.users".into(),
    });
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(wt.tabs.len(), 2, "no duplicate Table tab");
    assert_eq!(wt.active_tab, Some(users));

    ws.apply_ui_event(UiEvent::OpenObjectTab {
        worktree: a.clone(),
        object: "public.orders".into(),
    });
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(wt.tabs.len(), 3);
    assert_eq!(
        wt.tabs.last().unwrap().kind,
        TabKind::Table {
            object: "public.orders".into(),
            jump: None,
        }
    );
    assert_eq!(wt.active_tab, Some(wt.tabs.last().unwrap().id));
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
    });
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
        "Đã hết hạn"
    );

    // Writes of auto-approved sessions only arrive as audit lines.
    ws.apply_ui_event(UiEvent::AuditLogged {
        worktree: b.clone(),
        agent_session_id: "s2".into(),
        statement: "DELETE FROM t".into(),
        outcome: "executed".into(),
    });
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
        });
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
    assert_eq!(
        card_status(&r, NOW),
        "Agent đã tạm dừng — sẽ nhận kết quả khi quay lại"
    );

    r.active_waiters = 1;
    r.waiting_since_ms = Some(NOW);
    assert_eq!(card_status(&r, NOW), "Agent đang chờ (còn 90s)");
    assert_eq!(card_status(&r, NOW + 45_500), "Agent đang chờ (còn 45s)");
    assert_eq!(card_status(&r, NOW + 200_000), "Agent đang chờ (còn 0s)");
    // Without a start time the window counts from the request.
    r.waiting_since_ms = None;
    assert_eq!(card_status(&r, NOW + 30_000), "Agent đang chờ (còn 60s)");
    // The countdown follows the wait the agent actually asked for (clamped by the bridge).
    r.request.wait_secs = 20;
    r.waiting_since_ms = Some(NOW);
    assert_eq!(card_status(&r, NOW + 5_000), "Agent đang chờ (còn 15s)");

    r.state = ApprovalState::Expired;
    assert_eq!(card_status(&r, NOW), "Đã hết hạn");
    r.state = executed(3);
    assert_eq!(card_status(&r, NOW), "✓ 3 rows affected");
    r.state = executed(1);
    assert_eq!(card_status(&r, NOW), "✓ 1 row affected");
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
    }
}

fn open_object_event(key: &WorktreeKey, object: &str) -> UiEvent {
    UiEvent::OpenObjectTab {
        worktree: key.clone(),
        object: object.into(),
    }
}

fn shown(ws: &WorkspaceState, key: &WorktreeKey) -> Vec<manta_app::state::TabId> {
    ws.worktree(key).unwrap().shown_tabs()
}

#[test]
fn agent_opened_tab_beside_a_lone_agent_goes_to_the_background() {
    let a = db("a");
    let mut ws = WorkspaceState::default();
    let agent = ws.worktree_mut(&a).open_tab(agent_tab("s1"));
    ws.apply_ui_event(open_object_event(&a, "orders"));
    let wt = ws.worktree(&a).unwrap();
    let orders = wt.tabs.last().unwrap().id;
    assert_eq!(wt.groups().len(), 1, "never splits");
    assert_eq!(wt.groups()[0].tabs, vec![agent, orders]);
    assert_eq!(shown(&ws, &a), vec![agent], "terminal stays on top");
    assert_eq!(ws.worktree(&a).unwrap().active_tab, Some(agent));
}

#[test]
fn agent_opened_tab_shows_in_the_nearest_non_agent_group_without_focus() {
    use manta_app::state::SplitSide;
    let a = db("a");
    let mut ws = WorkspaceState::default();
    let wt = ws.worktree_mut(&a);
    let users = wt.open_object("users".into());
    let agent = wt.open_tab(agent_tab("s1"));
    let g = wt.group_of(users).unwrap();
    wt.split_tab(agent, g, SplitSide::Right);
    assert_eq!(wt.active_tab, Some(agent));

    ws.apply_ui_event(result_event(&a));
    let wt = ws.worktree(&a).unwrap();
    let result = wt.tabs.last().unwrap().id;
    assert_eq!(wt.groups()[0].tabs, vec![users, result]);
    assert_eq!(shown(&ws, &a), vec![result, agent]);
    assert_eq!(
        ws.worktree(&a).unwrap().active_tab,
        Some(agent),
        "focus stays"
    );
}

/// Review Focus 5: re-opening a table that sits behind the agent's terminal changes nothing.
#[test]
fn agent_reopening_a_table_behind_its_terminal_changes_nothing() {
    let a = db("a");
    let mut ws = WorkspaceState::default();
    let wt = ws.worktree_mut(&a);
    wt.open_object("orders".into());
    let agent = wt.open_tab(agent_tab("s1"));
    let before = ws.worktree(&a).unwrap().clone();
    ws.apply_ui_event(open_object_event(&a, "orders"));
    let wt = ws.worktree(&a).unwrap();
    assert_eq!(wt, &before);
    assert_eq!(wt.shown_tabs(), vec![agent]);
}

#[test]
fn agent_opened_tab_in_the_focused_group_takes_focus() {
    let a = db("a");
    let mut ws = WorkspaceState::default();
    ws.worktree_mut(&a).open_tab(TabKind::Query {
        draft: String::new(),
        saved: None,
    });
    ws.apply_ui_event(result_event(&a));
    let wt = ws.worktree(&a).unwrap();
    let result = wt.tabs.last().unwrap().id;
    assert_eq!(wt.shown_tabs(), vec![result]);
    assert_eq!(wt.active_tab, Some(result));
}

#[test]
fn approvals_button_targets_the_worktree_with_pending_approvals() {
    let (a, b, c) = (db("a"), db("b"), db("c"));
    let mut ws = WorkspaceState::default();
    // Nothing pending anywhere: the button only toggles the drawer.
    assert_eq!(ws.approvals_target(), None);

    let mut later = record("ap-c", &c, "s3", ApprovalState::Pending);
    later.request.created_at_ms = NOW + 5_000;
    ws.apply_approval_event(changed(&later), NOW);
    ws.apply_approval_event(
        changed(&record("ap-b", &b, "s2", ApprovalState::Pending)),
        NOW,
    );
    // No active worktree: the one with the oldest pending approval.
    assert_eq!(ws.approvals_target(), Some(b.clone()));

    // The active worktree has none: still the oldest elsewhere.
    ws.select_worktree(a.clone());
    assert_eq!(ws.approvals_target(), Some(b.clone()));

    // The active worktree has its own: keep it (toggle its drawer).
    ws.select_worktree(c.clone());
    assert_eq!(ws.approvals_target(), None);

    // Executing or finished cards are not pending.
    let running = ApprovalState::Executing {
        statement: "UPDATE users SET name='Z' WHERE id=1".into(),
        edited: false,
    };
    ws.apply_approval_event(changed(&record("ap-b", &b, "s2", running)), NOW);
    ws.select_worktree(a);
    assert_eq!(ws.approvals_target(), Some(c));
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
    assert_eq!(drawer_empty_text(0), "No approvals waiting");
    assert_eq!(drawer_empty_text(1), "No other approvals waiting");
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
fn arrival_driven_right_dock_triggers_only_on_new_undocked_approval() {
    let active = db("a");
    let inactive = db("b");
    let mut ws = WorkspaceState::default();
    ws.select_worktree(active.clone());

    // One agent tab is hidden behind a table tab; a second agent tab is visible in a split.
    let wt = ws.worktree_mut(&active);
    let hidden_agent_tab = wt.open_tab(TabKind::Agent {
        agent_session_id: "sess-hidden".into(),
    });
    let _table_tab = wt.open_tab(TabKind::Table {
        object: "users".into(),
        jump: None,
    });
    let visible_agent_tab = wt.open_tab(TabKind::Agent {
        agent_session_id: "sess-visible".into(),
    });
    let group = wt.group_of(hidden_agent_tab).unwrap();
    assert!(wt.split_tab(
        visible_agent_tab,
        group,
        manta_app::state::SplitSide::Right
    ));

    let mut dock = RightDockState::default();
    assert!(!dock.open);

    // 1. Approval from a visible (docked) agent tab does NOT auto-open RightDock.
    let docked_req = record("apr-docked", &active, "sess-visible", ApprovalState::Pending);
    assert!(ws.receive_approval_event(changed(&docked_req), NOW, &mut dock));
    assert!(
        !dock.open,
        "docked agent approvals must not force-open RightDock"
    );

    // 2. Approval from an agent tab hidden behind another tab IS undocked -> opens RightDock.
    let hidden_req = record("apr-hidden", &active, "sess-hidden", ApprovalState::Pending);
    assert!(ws.receive_approval_event(changed(&hidden_req), NOW + 1, &mut dock));
    assert!(dock.open);
    assert_eq!(dock.tab, RightDockTab::Approvals);

    // 3. Manual dismiss stays closed on updates to existing cards.
    dock.close();
    assert!(!dock.open);
    let mut waiter_update = hidden_req.clone();
    waiter_update.active_waiters = 1;
    assert!(!ws.receive_approval_event(changed(&waiter_update), NOW + 2, &mut dock));
    assert!(!dock.open);

    // 4. New pending approval in an inactive worktree is undocked -> reopens RightDock to Approvals.
    let inactive_req = record("apr-other", &inactive, "sess-other", ApprovalState::Pending);
    assert!(ws.receive_approval_event(changed(&inactive_req), NOW + 3, &mut dock));
    assert!(dock.open);
    assert_eq!(dock.tab, RightDockTab::Approvals);
}
