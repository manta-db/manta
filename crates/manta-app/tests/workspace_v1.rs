//! `workspace.json` version 1 as written by the first release that saved it: every later build
//! must still load it. The fixture was generated once from `WorkspaceState::capture` and is
//! frozen; never regenerate it.

use manta_app::state::{
    SavedTabKind, SavedWorkspace, SplitAxis, SplitNode, TabId, TabKind, Wake, WorkspaceState,
};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::agent_resume::{AgentSessionRecord, ProviderSession};
use manta_core::connection::WorktreeKey;
use manta_core::driver::{RoutineInfo, RoutineKind};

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
