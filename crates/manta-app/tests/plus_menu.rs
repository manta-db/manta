use manta_app::plus_menu::{
    PlusAction, PlusEntry, filter_plus_entries, plus_menu_entries, step_highlight,
};
use manta_core::agent::AgentKind;

fn labels(entries: &[PlusEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.label).collect()
}

#[test]
fn plus_menu_entries_order_and_shortcuts() {
    let entries = plus_menu_entries(
        &[(AgentKind::ClaudeCode, true), (AgentKind::Codex, false)],
        false,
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
            "Custom command"
        ]
    );
    let shortcuts: Vec<_> = entries.iter().map(|e| e.shortcut).collect();
    assert_eq!(
        shortcuts,
        [
            Some("Ctrl+N"),
            Some("Ctrl+O"),
            None,
            Some("Ctrl+Shift+A"),
            None,
            Some("Ctrl+Shift+D"),
            Some("Ctrl+Shift+Y"),
            None,
            None,
            None,
            None
        ]
    );
    let separators: Vec<_> = entries.iter().map(|e| e.separator_before).collect();
    assert_eq!(
        separators,
        [false, false, false, false, false, false, false, false, true, false, false]
    );
    assert_eq!(entries[0].action, PlusAction::NewQuery);
    assert_eq!(entries[2].action, PlusAction::NewTable);
    assert_eq!(entries[3].action, PlusAction::Approvals);
    assert_eq!(entries[4].action, PlusAction::OpenDbCli);
    assert_eq!(entries[5].action, PlusAction::OpenErDiagram);
    assert_eq!(entries[6].action, PlusAction::OpenCompareSync);
    assert_eq!(entries[7].action, PlusAction::OpenServerDashboard);
    assert_eq!(
        entries[8].action,
        PlusAction::LaunchAgent {
            kind: AgentKind::ClaudeCode
        }
    );
    assert_eq!(entries[10].action, PlusAction::CustomCommand);
    // Detected agent enabled, undetected one disabled; the custom command is always there.
    assert!(entries[8].enabled);
    assert!(!entries[9].enabled);
    assert!(entries[10].enabled);
    assert!(entries[0].enabled && entries[2].enabled && entries[3].enabled && entries[4].enabled);
}

#[test]
fn open_table_is_enabled() {
    let entries = plus_menu_entries(&[], false);
    let open_table = entries.iter().find(|e| e.label == "Open Table…").unwrap();
    assert_eq!(open_table.action, PlusAction::OpenTable);
    assert!(open_table.enabled);
    assert!(open_table.disabled_hint.is_none());
}

#[test]
fn new_table_entry_is_disabled_with_hint_when_read_only() {
    let rw = plus_menu_entries(&[], false);
    let nt_rw = rw
        .iter()
        .find(|e| e.action == PlusAction::NewTable)
        .unwrap();
    assert_eq!(nt_rw.label, "New Table");
    assert!(nt_rw.enabled);
    assert_eq!(nt_rw.disabled_hint, None);

    let ro = plus_menu_entries(&[], true);
    let nt_ro = ro
        .iter()
        .find(|e| e.action == PlusAction::NewTable)
        .unwrap();
    assert_eq!(nt_ro.label, "New Table");
    assert!(!nt_ro.enabled);
    assert_eq!(nt_ro.disabled_hint, Some("read-only"));
    // Other non-write menu items stay enabled in read-only mode.
    assert!(
        ro.iter()
            .find(|e| e.action == PlusAction::NewQuery)
            .unwrap()
            .enabled
    );
    assert!(
        ro.iter()
            .find(|e| e.action == PlusAction::OpenTable)
            .unwrap()
            .enabled
    );
    // Highlight skips the disabled New Table row (index 2).
    assert_eq!(step_highlight(&ro, 1, 1), Some(3));
}

#[test]
fn highlight_steps_over_disabled_entries_and_wraps() {
    // New Query (0), Open Table… (1), New Table (2), Approvals (3), DB CLI Terminal (4),
    // ER Diagram (5), Compare & Sync (6), Server Dashboard (7),
    // Claude Code (8), Codex (9, not found), Custom command (10).
    let entries = plus_menu_entries(
        &[(AgentKind::ClaudeCode, true), (AgentKind::Codex, false)],
        false,
    );
    assert_eq!(step_highlight(&entries, 0, 1), Some(1));
    assert_eq!(
        step_highlight(&entries, 8, 1),
        Some(10),
        "skips the disabled Codex"
    );
    assert_eq!(step_highlight(&entries, 10, -1), Some(8));
    assert_eq!(step_highlight(&entries, 10, 1), Some(0), "wraps to the top");
    assert_eq!(
        step_highlight(&entries, 0, -1),
        Some(10),
        "wraps to the bottom"
    );
    assert_eq!(
        step_highlight(&entries, 99, 1),
        Some(0),
        "out of range resets"
    );
    assert_eq!(step_highlight(&[], 0, 1), None);
    let disabled: Vec<PlusEntry> = entries
        .into_iter()
        .map(|e| PlusEntry {
            enabled: false,
            ..e
        })
        .collect();
    assert_eq!(step_highlight(&disabled, 0, 1), None);
}

#[test]
fn search_filters_by_label_case_insensitively() {
    let entries = plus_menu_entries(
        &[(AgentKind::ClaudeCode, true), (AgentKind::Codex, true)],
        false,
    );
    assert_eq!(
        labels(&filter_plus_entries(entries.clone(), "co")),
        ["Compare & Sync", "Claude Code", "Codex", "Custom command"]
    );
    assert_eq!(
        labels(&filter_plus_entries(entries.clone(), "  QUERY ")),
        ["New Query"]
    );
    assert_eq!(
        filter_plus_entries(entries.clone(), "").len(),
        entries.len()
    );
    assert!(filter_plus_entries(entries, "zzz").is_empty());
}

#[test]
fn filtered_list_keeps_separator_only_between_groups() {
    let entries = plus_menu_entries(
        &[(AgentKind::ClaudeCode, true), (AgentKind::Codex, true)],
        false,
    );
    // Only agent rows match: no leading separator.
    let agents = filter_plus_entries(entries.clone(), "c");
    assert!(!agents[0].separator_before);
    // Rows of both groups: the separator stays before the first agent row.
    let both = filter_plus_entries(entries, "e");
    let first_agent = both
        .iter()
        .position(|e| matches!(e.action, PlusAction::LaunchAgent { .. }))
        .unwrap();
    assert!(first_agent > 0 && both[first_agent].separator_before);
    assert_eq!(both.iter().filter(|e| e.separator_before).count(), 1);
}
