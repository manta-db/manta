use manta_app::plus_menu::{
    PlusAction, PlusEntry, filter_plus_entries, plus_menu_entries, step_highlight,
};
use manta_core::agent::AgentKind;

fn labels(entries: &[PlusEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.label).collect()
}

#[test]
fn plus_menu_entries_order_and_shortcuts() {
    let entries = plus_menu_entries(&[(AgentKind::ClaudeCode, true), (AgentKind::Codex, false)]);
    assert_eq!(
        labels(&entries),
        [
            "New Query",
            "Open Table…",
            "Approvals",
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
            Some("Ctrl+Shift+A"),
            None,
            None,
            None
        ]
    );
    let separators: Vec<_> = entries.iter().map(|e| e.separator_before).collect();
    assert_eq!(separators, [false, false, false, true, false, false]);
    assert_eq!(entries[0].action, PlusAction::NewQuery);
    assert_eq!(entries[2].action, PlusAction::Approvals);
    assert_eq!(
        entries[3].action,
        PlusAction::LaunchAgent {
            kind: AgentKind::ClaudeCode,
            split: false
        }
    );
    assert_eq!(entries[5].action, PlusAction::CustomCommand);
    // Detected agent enabled, undetected one disabled; the custom command is always there.
    assert!(entries[3].enabled);
    assert!(!entries[4].enabled);
    assert!(entries[5].enabled);
    assert!(entries[0].enabled && entries[2].enabled);
}

#[test]
fn open_table_is_enabled() {
    let entries = plus_menu_entries(&[]);
    let open_table = entries.iter().find(|e| e.label == "Open Table…").unwrap();
    assert_eq!(open_table.action, PlusAction::OpenTable);
    assert!(open_table.enabled);
    assert!(open_table.disabled_hint.is_none());
}

#[test]
fn highlight_steps_over_disabled_entries_and_wraps() {
    // New Query, Open Table…, Approvals, Claude Code, Codex (not found), Custom command.
    let entries = plus_menu_entries(&[(AgentKind::ClaudeCode, true), (AgentKind::Codex, false)]);
    assert_eq!(step_highlight(&entries, 0, 1), Some(1));
    assert_eq!(
        step_highlight(&entries, 3, 1),
        Some(5),
        "skips the disabled Codex"
    );
    assert_eq!(step_highlight(&entries, 5, -1), Some(3));
    assert_eq!(step_highlight(&entries, 5, 1), Some(0), "wraps to the top");
    assert_eq!(
        step_highlight(&entries, 0, -1),
        Some(5),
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
    let entries = plus_menu_entries(&[(AgentKind::ClaudeCode, true), (AgentKind::Codex, true)]);
    assert_eq!(
        labels(&filter_plus_entries(entries.clone(), "co")),
        ["Claude Code", "Codex", "Custom command"]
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
    let entries = plus_menu_entries(&[(AgentKind::ClaudeCode, true), (AgentKind::Codex, true)]);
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
