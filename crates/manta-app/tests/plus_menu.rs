use manta_app::plus_menu::{
    PlusAction, PlusAgentItem, PlusEntry, filter_plus_entries, plus_menu_entries, step_highlight,
};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::connection::EngineKind;

fn labels(entries: &[PlusEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.label.as_ref()).collect()
}

fn builtin_item(agent: BuiltInAgent, installed: bool) -> PlusAgentItem {
    PlusAgentItem {
        id: AgentId::BuiltIn(agent),
        label: agent.display_name().into(),
        installed,
        is_default: false,
    }
}

#[test]
fn plus_menu_entries_shows_installed_agents_and_hides_uninstalled_clutter() {
    let entries = plus_menu_entries(
        &[
            builtin_item(BuiltInAgent::ClaudeCode, true),
            builtin_item(BuiltInAgent::Codex, false),
            PlusAgentItem {
                id: AgentId::CustomProfile("p1".into()),
                label: "My Profile".into(),
                installed: true,
                is_default: false,
            },
        ],
        false,
        None,
    );
    assert_eq!(
        labels(&entries),
        [
            "New Query",
            "Open Table…",
            "New Table",
            "Approvals",
            "DB CLI Terminal",
            "ER Diagram",
            "Compare & Sync",
            "Server Dashboard",
            "Claude Code",
            "My Profile",
            "Custom command"
        ]
    );
    let separators: Vec<_> = entries.iter().map(|e| e.separator_before).collect();
    assert_eq!(
        separators,
        [false, false, false, false, false, false, false, false, true, false, false]
    );
    assert_eq!(
        entries[8].action,
        PlusAction::LaunchAgent {
            id: AgentId::BuiltIn(BuiltInAgent::ClaudeCode)
        }
    );
    assert_eq!(
        entries[9].action,
        PlusAction::LaunchAgent {
            id: AgentId::CustomProfile("p1".into())
        }
    );
    assert_eq!(entries[10].action, PlusAction::CustomCommand);
    assert!(entries[8].enabled && entries[9].enabled && entries[10].enabled);
}

#[test]
fn zero_installed_agents_shows_hints_and_configure_entry() {
    let entries = plus_menu_entries(
        &[
            builtin_item(BuiltInAgent::ClaudeCode, false),
            builtin_item(BuiltInAgent::Codex, false),
        ],
        false,
        None,
    );
    assert_eq!(
        labels(&entries),
        [
            "New Query",
            "Open Table…",
            "New Table",
            "Approvals",
            "DB CLI Terminal",
            "ER Diagram",
            "Compare & Sync",
            "Server Dashboard",
            "Claude Code",
            "Codex",
            "Configure AI Agents…",
            "Custom command"
        ]
    );
    assert!(!entries[8].enabled);
    assert_eq!(entries[8].disabled_hint, Some("not found"));
    assert!(!entries[9].enabled);
    assert_eq!(entries[10].action, PlusAction::ConfigureAiAgents);
    assert!(entries[10].enabled);
    assert_eq!(entries[11].action, PlusAction::CustomCommand);
}

#[test]
fn new_table_entry_is_disabled_with_hint_when_read_only() {
    let ro = plus_menu_entries(&[], true, None);
    let nt_ro = ro
        .iter()
        .find(|e| e.action == PlusAction::NewTable)
        .unwrap();
    assert!(!nt_ro.enabled);
    assert_eq!(nt_ro.disabled_hint, Some("read-only"));
    assert_eq!(step_highlight(&ro, 1, 1), Some(3));
}

#[test]
fn cli_entry_is_disabled_when_the_tool_has_no_read_only_mode() {
    let cli = |engine, read_only| {
        plus_menu_entries(&[], read_only, Some(engine))
            .into_iter()
            .find(|e| e.action == PlusAction::OpenDbCli)
            .unwrap()
    };
    let redis = cli(EngineKind::Redis, true);
    assert!(!redis.enabled);
    assert_eq!(redis.disabled_hint, Some("read-only"));
    assert!(cli(EngineKind::Redis, false).enabled);
    assert!(cli(EngineKind::Postgres, true).enabled);
}

#[test]
fn highlight_steps_over_disabled_entries_and_wraps() {
    let entries = plus_menu_entries(&[], false, None);
    // Indices 8 (Claude Code) and 9 (Codex) are disabled; 10 is Configure AI Agents….
    assert_eq!(step_highlight(&entries, 7, 1), Some(10));
    assert_eq!(step_highlight(&entries, 10, -1), Some(7));
    assert_eq!(step_highlight(&entries, 11, 1), Some(0));
    assert_eq!(step_highlight(&entries, 0, -1), Some(11));
    assert_eq!(step_highlight(&[], 0, 1), None);
}

#[test]
fn search_filters_by_label_and_keeps_separator_only_between_groups() {
    let entries = plus_menu_entries(
        &[
            builtin_item(BuiltInAgent::ClaudeCode, true),
            builtin_item(BuiltInAgent::Codex, true),
        ],
        false,
        None,
    );
    assert_eq!(
        labels(&filter_plus_entries(entries.clone(), "co")),
        ["Compare & Sync", "Claude Code", "Codex", "Custom command"]
    );
    let agents_only = filter_plus_entries(entries.clone(), "codex");
    assert!(!agents_only[0].separator_before);
    let both = filter_plus_entries(entries, "e");
    let first_agent = both
        .iter()
        .position(|e| matches!(e.action, PlusAction::LaunchAgent { .. }))
        .unwrap();
    assert!(first_agent > 0 && both[first_agent].separator_before);
    assert_eq!(both.iter().filter(|e| e.separator_before).count(), 1);
}

#[test]
fn plus_menu_gates_actions_for_redis_and_postgres() {
    let pg = plus_menu_entries(&[], false, Some(EngineKind::Postgres));
    let pg_labels = labels(&pg);
    assert!(pg_labels.contains(&"New Table"));
    assert!(pg_labels.contains(&"DB CLI Terminal"));
    assert!(pg_labels.contains(&"ER Diagram"));
    assert!(pg_labels.contains(&"Compare & Sync"));
    assert!(pg_labels.contains(&"Server Dashboard"));

    let redis = plus_menu_entries(&[], false, Some(EngineKind::Redis));
    let redis_labels = labels(&redis);
    assert!(redis_labels.contains(&"New Query"));
    assert!(redis_labels.contains(&"Open Table…"));
    assert!(redis_labels.contains(&"Approvals"));
    assert!(!redis_labels.contains(&"New Table"));
    assert!(redis_labels.contains(&"DB CLI Terminal"));
    assert!(!redis_labels.contains(&"ER Diagram"));
    assert!(!redis_labels.contains(&"Compare & Sync"));
    assert!(redis_labels.contains(&"Server Dashboard"));
}
