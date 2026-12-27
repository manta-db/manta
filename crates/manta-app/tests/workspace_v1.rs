//! `workspace.json` version 1 as written by the first release that saved it: every later build
//! must still load it. The fixture was generated once from `WorkspaceState::capture` and is
//! frozen; never regenerate it.

use manta_app::keyvalue::{search_pattern, search_text};
use manta_app::state::{
    SavedTabKind, SavedWorkspace, SplitAxis, SplitNode, SplitSide, TabId, TabKind, Wake,
    WorkspaceState, WorktreeState,
};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::agent_resume::{AgentSessionRecord, ProviderSession};
use manta_core::connection::WorktreeKey;
use manta_core::driver::{RoutineInfo, RoutineKind};
use manta_core::keyvalue::KvBytes;

const V1: &str = include_str!("fixtures/workspace_v1.json");

#[test]
fn v1_file_loads_and_restores() {
    let saved: SavedWorkspace = serde_json::from_str(V1).unwrap();
    assert_eq!(saved.version, 1);
    assert_eq!(
        saved
            .last_database_for_connection
            .get("conn-1")
            .map(String::as_str),
        Some("appdb")
    );
    let query_file = saved.worktrees[0].tabs.iter().find_map(|t| match &t.kind {
        SavedTabKind::Plain(TabKind::Query { file, .. }) => file.clone(),
        _ => None,
    });
    assert_eq!(
        query_file,
        Some("/nonexistent/manta-fixture/report.sql".into())
    );

    let key = WorktreeKey::new("conn-1", "appdb");
    let (ws, wakes) = WorkspaceState::restore(saved);
    let wt = ws.worktree(&key).unwrap();
    let kinds: Vec<_> = wt.tabs.iter().map(|t| (t.id.0, t.kind.clone())).collect();
    let agent_session_id = match &kinds[7].1 {
        TabKind::Agent { agent_session_id } => agent_session_id.clone(),
        other => panic!("expected an Agent tab, got {other:?}"),
    };
    assert_eq!(
        kinds,
        vec![
            (
                1,
                TabKind::Table {
                    object: "public.users".into(),
                    jump: Some("\"id\" = 42".into()),
                }
            ),
            (
                2,
                // The linked file does not exist here: the draft stays, the link goes.
                TabKind::Query {
                    draft: "select * from users".into(),
                    saved: Some("saved-1".into()),
                    file: None,
                }
            ),
            (
                3,
                TabKind::Schema {
                    object: "public.orders".into(),
                }
            ),
            (
                4,
                TabKind::ErDiagram {
                    schema: Some("public".into()),
                }
            ),
            (
                5,
                TabKind::Routine {
                    routine: RoutineInfo {
                        kind: RoutineKind::Function,
                        schema: Some("public".into()),
                        name: "add".into(),
                        signature: Some("a integer, b integer".into()),
                        table: None,
                    },
                }
            ),
            (6, TabKind::CompareSync),
            (7, TabKind::ServerDashboard),
            (8, TabKind::Agent { agent_session_id }),
            (
                9,
                TabKind::Cli {
                    label: "psql".into(),
                }
            ),
        ]
    );
    assert_eq!(wt.tabs[1].title, "Query");
    assert_eq!(wt.tabs[3].title, "ER · public");

    let record = AgentSessionRecord {
        agent: AgentId::BuiltIn(BuiltInAgent::ClaudeCode),
        custom_command: None,
        account: Some("system".into()),
        provider_session: Some(ProviderSession {
            id: "6f1c2b9e-1d1a-4b7e-9a51-0c1f0e2d3a4b".into(),
            transcript_path: None,
        }),
        cwd: "/home/user/repo".into(),
    };
    assert_eq!(wakes.len(), 2);
    assert_eq!(
        wakes.get(&(key.clone(), TabId(8))),
        Some(&Wake::Agent(record))
    );
    assert_eq!(wakes.get(&(key.clone(), TabId(9))), Some(&Wake::Cli));

    let layouts = wt.layouts();
    assert_eq!(layouts.tabs().len(), 8);
    let work = layouts.get(layouts.active().unwrap()).unwrap();
    assert_eq!(work.name.as_deref(), Some("work"));
    assert_eq!(work.focused, TabId(2));
    match &work.root {
        SplitNode::Split { axis, children, .. } => {
            assert_eq!(*axis, SplitAxis::Horizontal);
            assert_eq!(
                children,
                &vec![SplitNode::Leaf(TabId(1)), SplitNode::Leaf(TabId(2))]
            );
        }
        other => panic!("expected a split, got {other:?}"),
    }
    assert_eq!(wt.active_tab(), Some(TabId(2)));
}

#[test]
fn keyvalue_tab_round_trips_in_workspace_json() {
    let key = WorktreeKey::new("redis-1", "db0");
    let raw = KvBytes(vec![0xff]);
    let mut ws = WorkspaceState::default();
    let wt = ws.worktree_mut(&key);
    let users = wt.open_keyvalue("user:*".into());
    wt.set_selected_key(users, Some(raw.display()));
    wt.open_keyvalue("*".into());

    let json = serde_json::to_string(&ws.capture(|_, _, _| None, &Default::default())).unwrap();
    let (back, wakes) = WorkspaceState::restore(serde_json::from_str(&json).unwrap());
    let restored = back.worktree(&key).unwrap();
    assert!(wakes.is_empty());
    assert_eq!(restored, ws.worktree(&key).unwrap());
    let TabKind::KeyValue {
        pattern,
        selected_key: Some(selected),
    } = &restored.tabs[0].kind
    else {
        panic!("expected a selected key, got {:?}", restored.tabs[0].kind);
    };
    assert_eq!(pattern, "user:*");
    assert_eq!(KvBytes::parse_display(selected).unwrap(), raw);

    // A tab saved without a selection has no `selected_key` at all.
    let bare: TabKind = serde_json::from_str(r#"{"KeyValue":{"pattern":"*"}}"#).unwrap();
    assert_eq!(bare, restored.tabs[1].kind);
    assert_eq!(serde_json::to_string(&bare).unwrap(), r#"{"KeyValue":{"pattern":"*"}}"#);
}

#[test]
fn a_pattern_with_a_tab_keeps_its_own_tab_after_a_restart() {
    let key = WorktreeKey::new("redis-1", "db0");
    let patterns = ["tab\there:*", "tabhere:*", "tab here:*", "line\nbreak:*"];
    let mut ws = WorkspaceState::default();
    for pattern in patterns {
        ws.worktree_mut(&key).open_keyvalue(pattern.into());
    }
    let json = serde_json::to_string(&ws.capture(|_, _, _| None, &Default::default())).unwrap();
    let (mut back, _) = WorkspaceState::restore(serde_json::from_str(&json).unwrap());
    let tabs = &back.worktree(&key).unwrap().tabs;
    for (tab, saved) in tabs.iter().zip(patterns) {
        let TabKind::KeyValue { pattern, .. } = &tab.kind else {
            panic!("{:?}", tab.kind);
        };
        assert_eq!(search_pattern(&search_text(pattern)), saved);
    }
    let titles: Vec<_> = tabs.iter().map(|tab| tab.title.as_str()).collect();
    let shown = [r#""tab\x09here:*""#, "tabhere:*", "tab here:*", r#""line\x0abreak:*""#];
    assert_eq!(titles, shown);
    let first = tabs[0].id;
    assert_eq!(back.worktree_mut(&key).open_keyvalue(patterns[0].into()), first);
}

#[test]
fn saved_table_tab_on_key_value_connection_becomes_keyvalue() {
    let (redis, pg) = (WorktreeKey::new("redis-1", "db0"), WorktreeKey::new("pg-1", "app"));
    let mut ws = WorkspaceState::default();
    for key in [&redis, &pg] {
        let wt = ws.worktree_mut(key);
        let users = wt.open_object("user:*".into());
        let query = TabKind::Query {
            draft: "GET a".into(),
            saved: None,
            file: None,
        };
        wt.open_tab_beside(users, query, SplitSide::Right);
        wt.open_jump("user:*".into(), "42".into(), "user:* · 42".into());
        wt.activate_tab(users);
    }
    let json = serde_json::to_string(&ws.capture(|_, _, _| None, &Default::default())).unwrap();
    let (mut ws, _) = WorkspaceState::restore(serde_json::from_str(&json).unwrap());
    let before = ws.worktree(&redis).unwrap().clone();
    let pg_before = ws.worktree(&pg).unwrap().clone();

    ws.migrate_keyvalue_tabs(|id| id == "redis-1");

    let wt = ws.worktree(&redis).unwrap();
    let users = TabKind::KeyValue {
        pattern: "user:*".into(),
        selected_key: None,
    };
    let kinds: Vec<_> = wt.tabs.iter().map(|t| t.kind.clone()).collect();
    assert_eq!(
        kinds,
        vec![users.clone(), before.tabs[1].kind.clone(), users],
        "both tables become keys, the jump filter goes"
    );
    let titles: Vec<_> = wt.tabs.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["user:*", "Query", "user:*"]);
    let ids = |wt: &WorktreeState| wt.tabs.iter().map(|t| t.id).collect::<Vec<_>>();
    assert_eq!(ids(wt), ids(&before));
    assert_eq!(wt.layouts(), before.layouts());
    assert_eq!(wt.active_tab(), before.active_tab());
    assert_eq!(ws.worktree(&pg).unwrap(), &pg_before);

    let migrated = ws.worktree(&redis).unwrap().clone();
    ws.migrate_keyvalue_tabs(|id| id == "redis-1");
    assert_eq!(ws.worktree(&redis).unwrap(), &migrated, "a second run changes nothing");
}
