use std::any::Any as _;

use gpui_kit::{KeyBinding, Keystroke};
use manta_app::ui::shortcuts::{
    COMPARE_SYNC, COMPARE_SYNC_SHORTCUT_LABEL, ClosePane, CloseTab, CopyGridCell, DeleteGridRows,
    ENGINE_PICKER, ER_DIAGRAM, ER_DIAGRAM_SHORTCUT_LABEL, FocusPaneDown, FocusPaneLeft,
    FocusPaneRight, FocusPaneUp, INPUT, NewTab, NextAgent, NextTab, OpenCompareSync,
    OpenConnectionHub, OpenErDiagram, OpenSettings, OpenShortcuts, PeekReference, PrevAgent,
    PrevTab, QUERY_RESULT_GRID, QUERY_VIEW, RefreshErDiagram, RenameTab, RunQuery, SelectCellDown,
    SelectCellLeft, SelectCellRight, SelectCellUp, SelectTab1, SelectTab9, SplitDown, SplitRight,
    SwapPaneDown, SwapPaneLeft, SwapPaneRight, SwapPaneUp, TABLE_GRID, TERMINAL,
    ToggleCompactDensity, ToggleExplorer, ToggleInspector, ToggleRightDock, WORKSPACE, ZoomPane,
    allowed_in_terminal, filter_shortcut_entries, find_shortcut_conflict, key_bindings,
    shortcut_reference_entries,
};

fn ks(source: &'static str) -> Keystroke {
    Keystroke::parse(source).expect("valid keystroke")
}

#[test]
fn terminal_focus_gating() {
    for chord in ["ctrl-k", "ctrl-n", "ctrl-o", "ctrl-b", "escape"] {
        assert!(
            !allowed_in_terminal(&ks(chord)),
            "{chord} must reach the terminal"
        );
    }
    for chord in ["ctrl-shift-a", "ctrl-shift-b", "ctrl-shift-p"] {
        assert!(
            allowed_in_terminal(&ks(chord)),
            "{chord} must stay app-wide"
        );
    }
    for chord in ["ctrl-shift-c", "ctrl-shift-v"] {
        assert!(
            !allowed_in_terminal(&ks(chord)),
            "{chord} is terminal copy/paste"
        );
    }
    // Other modifiers on an allowlisted key do not count.
    for chord in ["ctrl-a", "shift-a", "ctrl-alt-shift-a", "ctrl-shift-cmd-p"] {
        assert!(!allowed_in_terminal(&ks(chord)), "{chord}");
    }
}

/// Whether `binding` is the single chord `chord`.
fn is_chord(binding: &KeyBinding, chord: &'static str) -> bool {
    matches!(binding.keystrokes(), [k] if *k.inner() == ks(chord))
}

#[test]
fn bindings_gate_terminal_chords_by_context() {
    let bindings = key_bindings();
    let context_of = |chord: &'static str| {
        let binding = bindings
            .iter()
            .find(|b| {
                is_chord(b, chord)
                    && b.predicate()
                        .is_some_and(|p| p.to_string().starts_with("Workspace"))
            })
            .unwrap_or_else(|| panic!("no app binding for {chord}"));
        binding.predicate().unwrap().to_string()
    };
    for chord in ["ctrl-k", "ctrl-n", "ctrl-o", "ctrl-b", "escape"] {
        assert_eq!(context_of(chord), "Workspace && !Terminal", "{chord}");
    }
    for chord in ["ctrl-shift-a", "ctrl-shift-b", "ctrl-shift-p"] {
        assert_eq!(context_of(chord), "Workspace", "{chord}");
    }
    // Copy/paste chords are never bound by the app.
    assert!(
        bindings
            .iter()
            .all(|b| !is_chord(b, "ctrl-shift-c") && !is_chord(b, "ctrl-shift-v"))
    );
}

/// Save in a Query tab is bound only inside the tab, so it never shadows other views.
#[test]
fn save_query_is_bound_in_query_tabs() {
    let chord = if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    };
    let bindings = key_bindings();
    let binding = bindings
        .iter()
        .find(|b| is_chord(b, chord))
        .expect("save binding");
    assert_eq!(binding.predicate().unwrap().to_string(), "QueryView");
}

/// Explain (Ctrl+E) and Explain Analyze (Ctrl+Shift+E), Cmd on macOS, only inside Query tabs.
/// On macOS Ctrl+E stays the editor's "move to end of line".
#[test]
fn explain_chords_are_bound_in_query_tabs() {
    let (plain, analyze) = if cfg!(target_os = "macos") {
        ("cmd-e", "cmd-shift-e")
    } else {
        ("ctrl-e", "ctrl-shift-e")
    };
    let bindings = key_bindings();
    for chord in [plain, analyze] {
        let binding = bindings
            .iter()
            .find(|b| is_chord(b, chord))
            .unwrap_or_else(|| panic!("no binding for {chord}"));
        assert_eq!(binding.predicate().unwrap().to_string(), "QueryView");
    }
}

#[test]
fn history_chords_are_bound() {
    let bindings = key_bindings();
    let bound = |chord: &'static str, context: &str| {
        bindings
            .iter()
            .any(|b| is_chord(b, chord) && b.predicate().is_some_and(|p| p.to_string() == context))
    };
    let (toggle, copy) = if cfg!(target_os = "macos") {
        ("cmd-y", "cmd-c")
    } else {
        ("ctrl-shift-h", "ctrl-c")
    };
    assert!(bound(toggle, "QueryView"));
    assert!(bound("up", "HistoryDrawer") && bound("down", "HistoryDrawer"));
    assert!(bound("enter", "HistoryList") && bound("delete", "HistoryList"));
    assert!(bound(copy, "HistoryList"));
}

#[test]
fn engine_picker_keys_are_bound() {
    let bindings = key_bindings();
    let bound = |chord: &'static str| {
        bindings.iter().any(|b| {
            is_chord(b, chord)
                && b.predicate()
                    .is_some_and(|p| p.to_string() == ENGINE_PICKER)
        })
    };
    assert!(bound("up") && bound("down") && bound("enter"));
}

#[test]
fn table_grid_chords_are_scoped_to_table_grid() {
    let bindings = key_bindings();
    let copy_chord = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    let copy_bindings: Vec<_> = bindings
        .iter()
        .filter(|b| b.action().type_id() == CopyGridCell.type_id())
        .collect();
    assert_eq!(
        copy_bindings.len(),
        2,
        "expected CopyGridCell bindings in TableGrid and QueryResultGrid"
    );
    for b in &copy_bindings {
        assert!(is_chord(b, copy_chord));
    }
    let copy_contexts: Vec<_> = copy_bindings
        .iter()
        .map(|b| b.predicate().unwrap().to_string())
        .collect();
    assert!(copy_contexts.contains(&TABLE_GRID.to_string()));
    assert!(copy_contexts.contains(&QUERY_RESULT_GRID.to_string()));

    let delete_bindings: Vec<_> = bindings
        .iter()
        .filter(|b| b.action().type_id() == DeleteGridRows.type_id())
        .collect();
    assert!(
        !delete_bindings.is_empty(),
        "expected DeleteGridRows binding(s)"
    );
    assert!(delete_bindings.iter().any(|b| is_chord(b, "delete")));
    for b in &delete_bindings {
        assert_eq!(b.predicate().unwrap().to_string(), TABLE_GRID);
    }
}

#[test]
fn er_diagram_shortcuts_are_bound_and_terminal_gated() {
    let open_chord = if cfg!(target_os = "macos") {
        "cmd-shift-d"
    } else {
        "ctrl-shift-d"
    };
    let refresh_chord = if cfg!(target_os = "macos") {
        "cmd-r"
    } else {
        "ctrl-r"
    };
    let expected_label = if cfg!(target_os = "macos") {
        "Cmd+Shift+D"
    } else {
        "Ctrl+Shift+D"
    };
    assert_eq!(ER_DIAGRAM, "ErDiagram");
    assert_eq!(ER_DIAGRAM_SHORTCUT_LABEL, expected_label);
    assert!(!allowed_in_terminal(&ks("ctrl-shift-d")));
    assert!(!allowed_in_terminal(&ks(open_chord)));

    let bindings = key_bindings();
    let open_bindings: Vec<_> = bindings
        .iter()
        .filter(|b| b.action().type_id() == OpenErDiagram.type_id())
        .collect();
    assert_eq!(open_bindings.len(), 1, "expected 1 OpenErDiagram binding");
    assert!(is_chord(open_bindings[0], open_chord));
    assert_eq!(
        open_bindings[0].predicate().unwrap().to_string(),
        format!("{WORKSPACE} && !{TERMINAL}")
    );

    let refresh_bindings: Vec<_> = bindings
        .iter()
        .filter(|b| b.action().type_id() == RefreshErDiagram.type_id())
        .collect();
    assert_eq!(
        refresh_bindings.len(),
        1,
        "expected 1 RefreshErDiagram binding"
    );
    assert!(is_chord(refresh_bindings[0], refresh_chord));
    assert_eq!(
        refresh_bindings[0].predicate().unwrap().to_string(),
        ER_DIAGRAM
    );
}

#[test]
fn compare_sync_shortcut_is_bound_and_terminal_gated() {
    let open_chord = if cfg!(target_os = "macos") {
        "cmd-shift-y"
    } else {
        "ctrl-shift-y"
    };
    let expected_label = if cfg!(target_os = "macos") {
        "Cmd+Shift+Y"
    } else {
        "Ctrl+Shift+Y"
    };
    assert_eq!(COMPARE_SYNC, "CompareSync");
    assert_eq!(COMPARE_SYNC_SHORTCUT_LABEL, expected_label);
    assert!(!allowed_in_terminal(&ks("ctrl-shift-y")));
    assert!(!allowed_in_terminal(&ks(open_chord)));

    let bindings = key_bindings();
    let open_bindings: Vec<_> = bindings
        .iter()
        .filter(|b| b.action().type_id() == OpenCompareSync.type_id())
        .collect();
    assert_eq!(open_bindings.len(), 1, "expected 1 OpenCompareSync binding");
    assert!(is_chord(open_bindings[0], open_chord));
    assert_eq!(
        open_bindings[0].predicate().unwrap().to_string(),
        format!("{WORKSPACE} && !{TERMINAL}")
    );
}

#[test]
fn query_result_grid_preserves_ctrl_enter_for_run_query() {
    assert_eq!(QUERY_RESULT_GRID, "QueryResultGrid");
    let bindings = key_bindings();

    let run_chord = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    let copy_chord = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    };

    // QueryResultGrid must NEVER bind ctrl-enter / cmd-enter so QueryView's RunQuery fires.
    assert!(
        !bindings.iter().any(|b| {
            (is_chord(b, "ctrl-enter") || is_chord(b, "cmd-enter"))
                && b.predicate()
                    .is_some_and(|p| p.to_string() == QUERY_RESULT_GRID)
        }),
        "QueryResultGrid must not bind ctrl-enter or cmd-enter"
    );

    let has_binding = |chord: &'static str, context: &str, action_type: std::any::TypeId| {
        bindings.iter().any(|b| {
            is_chord(b, chord)
                && b.predicate().is_some_and(|p| p.to_string() == context)
                && b.action().type_id() == action_type
        })
    };

    // PeekReference in QueryResultGrid uses alt-enter (Option+Enter on macOS).
    assert!(has_binding(
        "alt-enter",
        QUERY_RESULT_GRID,
        PeekReference.type_id()
    ));

    // Ctrl+Enter / Cmd+Enter stays bound in QueryView (RunQuery) and TableGrid (PeekReference).
    assert!(has_binding(run_chord, QUERY_VIEW, RunQuery.type_id()));
    assert!(has_binding(run_chord, TABLE_GRID, PeekReference.type_id()));

    // Grid navigation, inspector toggle, and cell copy inside QueryResultGrid.
    assert!(has_binding("up", QUERY_RESULT_GRID, SelectCellUp.type_id()));
    assert!(has_binding(
        "down",
        QUERY_RESULT_GRID,
        SelectCellDown.type_id()
    ));
    assert!(has_binding(
        "left",
        QUERY_RESULT_GRID,
        SelectCellLeft.type_id()
    ));
    assert!(has_binding(
        "right",
        QUERY_RESULT_GRID,
        SelectCellRight.type_id()
    ));
    assert!(has_binding(
        "space",
        QUERY_RESULT_GRID,
        ToggleInspector.type_id()
    ));
    assert!(has_binding(
        copy_chord,
        QUERY_RESULT_GRID,
        CopyGridCell.type_id()
    ));
}

#[test]
fn explorer_and_right_dock_chords_preserve_terminal_gating() {
    assert!(!allowed_in_terminal(&ks("ctrl-b")));
    assert!(allowed_in_terminal(&ks("ctrl-shift-b")));

    let bindings = key_bindings();

    let explorer = bindings
        .iter()
        .find(|b| b.action().type_id() == ToggleExplorer.type_id())
        .expect("ToggleExplorer binding");
    assert!(is_chord(explorer, "ctrl-b"));
    assert_eq!(
        explorer.predicate().unwrap().to_string(),
        format!("{WORKSPACE} && !{TERMINAL}")
    );

    let right_dock = bindings
        .iter()
        .find(|b| b.action().type_id() == ToggleRightDock.type_id())
        .expect("ToggleRightDock binding");
    assert!(is_chord(right_dock, "ctrl-shift-b"));
    assert_eq!(right_dock.predicate().unwrap().to_string(), WORKSPACE);

    // Legacy dual-sidebar chords must not leave duplicate bindings on ctrl-b / ctrl-shift-b.
    assert_eq!(bindings.iter().filter(|b| is_chord(b, "ctrl-b")).count(), 1);
    assert_eq!(
        bindings
            .iter()
            .filter(|b| is_chord(b, "ctrl-shift-b"))
            .count(),
        1
    );

    // OpenConnectionHub and ToggleCompactDensity are palette/UI actions with no bound chord.
    assert!(
        bindings
            .iter()
            .all(|b| b.action().type_id() != OpenConnectionHub.type_id())
    );
    assert!(
        bindings
            .iter()
            .all(|b| b.action().type_id() != ToggleCompactDensity.type_id())
    );
}

#[test]
fn settings_and_shortcuts_chords_respect_terminal_gating() {
    let (settings_chord, shortcuts_chord) = if cfg!(target_os = "macos") {
        ("cmd-,", "cmd-/")
    } else {
        ("ctrl-,", "ctrl-/")
    };
    assert!(!allowed_in_terminal(&ks("ctrl-,")));
    assert!(!allowed_in_terminal(&ks("ctrl-/")));
    assert!(!allowed_in_terminal(&ks(settings_chord)));
    assert!(!allowed_in_terminal(&ks(shortcuts_chord)));

    let bindings = key_bindings();

    let settings_bindings: Vec<_> = bindings
        .iter()
        .filter(|b| b.action().type_id() == OpenSettings.type_id())
        .collect();
    assert_eq!(settings_bindings.len(), 1);
    assert!(is_chord(settings_bindings[0], settings_chord));
    assert_eq!(
        settings_bindings[0].predicate().unwrap().to_string(),
        format!("{WORKSPACE} && !{TERMINAL}")
    );

    let shortcuts_bindings: Vec<_> = bindings
        .iter()
        .filter(|b| b.action().type_id() == OpenShortcuts.type_id())
        .collect();
    assert_eq!(shortcuts_bindings.len(), 1);
    assert!(is_chord(shortcuts_bindings[0], shortcuts_chord));
    assert_eq!(
        shortcuts_bindings[0].predicate().unwrap().to_string(),
        format!("{WORKSPACE} && !{TERMINAL}")
    );
}

#[test]
fn filter_shortcut_entries_matches_action_keys_and_scope() {
    let empty = std::collections::BTreeMap::new();
    let all = shortcut_reference_entries();
    assert!(!all.is_empty());
    assert_eq!(filter_shortcut_entries("", &empty), all);
    assert_eq!(filter_shortcut_entries("   ", &empty), all);

    let by_action = filter_shortcut_entries("settings", &empty);
    assert!(
        by_action
            .iter()
            .any(|e| e.action.to_lowercase().contains("settings"))
    );

    let key_query = if cfg!(target_os = "macos") {
        "cmd+,"
    } else {
        "ctrl+,"
    };
    let by_keys = filter_shortcut_entries(key_query, &empty);
    assert!(
        by_keys
            .iter()
            .any(|e| e.keys.eq_ignore_ascii_case(key_query))
    );

    let by_scope = filter_shortcut_entries("query", &empty);
    assert!(
        by_scope
            .iter()
            .any(|e| e.scope.eq_ignore_ascii_case("query"))
    );

    assert!(filter_shortcut_entries("zzzz_no_such_shortcut", &empty).is_empty());
}

#[test]
fn close_pane_is_bound_and_terminal_gated() {
    assert!(!allowed_in_terminal(&ks("ctrl-w")));
    let bindings = key_bindings();
    let close = bindings
        .iter()
        .find(|b| b.action().type_id() == ClosePane.type_id())
        .expect("ClosePane binding");
    assert!(is_chord(close, "ctrl-w"));
    assert_eq!(
        close.predicate().unwrap().to_string(),
        format!("{WORKSPACE} && !{TERMINAL}")
    );
}

fn os(mac: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

/// Whether some binding for `chord` resolves to action type `ty`.
fn bound(bindings: &[KeyBinding], chord: &'static str, ty: std::any::TypeId) -> bool {
    bindings
        .iter()
        .any(|b| is_chord(b, chord) && b.action().type_id() == ty)
}

#[test]
fn tab_and_pane_chords_are_bound() {
    let b = key_bindings();
    let rows: Vec<(&'static str, std::any::TypeId)> = vec![
        (os("cmd-1", "ctrl-1"), SelectTab1.type_id()),
        (os("cmd-9", "ctrl-9"), SelectTab9.type_id()),
        ("ctrl-tab", NextTab.type_id()),
        ("ctrl-pagedown", NextTab.type_id()),
        ("alt-]", NextTab.type_id()),
        ("ctrl-shift-tab", PrevTab.type_id()),
        ("ctrl-pageup", PrevTab.type_id()),
        ("alt-[", PrevTab.type_id()),
        (os("cmd-t", "ctrl-shift-t"), NewTab.type_id()),
        (os("cmd-d", "ctrl-shift-o"), SplitRight.type_id()),
        (os("cmd-shift-j", "ctrl-shift-j"), SplitDown.type_id()),
        (os("cmd-shift-w", "ctrl-shift-w"), CloseTab.type_id()),
        (os("cmd-shift-m", "ctrl-shift-m"), ZoomPane.type_id()),
        ("f2", RenameTab.type_id()),
        ("alt-h", FocusPaneLeft.type_id()),
        ("alt-left", FocusPaneLeft.type_id()),
        ("alt-j", FocusPaneDown.type_id()),
        ("alt-k", FocusPaneUp.type_id()),
        ("alt-l", FocusPaneRight.type_id()),
        ("alt-right", FocusPaneRight.type_id()),
        ("alt-shift-h", SwapPaneLeft.type_id()),
        ("alt-shift-j", SwapPaneDown.type_id()),
        ("alt-shift-k", SwapPaneUp.type_id()),
        ("alt-shift-l", SwapPaneRight.type_id()),
        ("alt-down", NextAgent.type_id()),
        ("alt-up", PrevAgent.type_id()),
    ];
    for (chord, ty) in rows {
        assert!(bound(&b, chord, ty), "{chord} unbound");
    }
}

#[test]
fn pane_chords_pass_terminal_others_do_not() {
    for chord in [
        "alt-h",
        "alt-shift-l",
        "alt-left",
        "alt-up",
        "alt-]",
        "ctrl-3",
        "ctrl-shift-w",
        "ctrl-tab",
        "ctrl-pagedown",
    ] {
        assert!(allowed_in_terminal(&ks(chord)), "{chord}");
    }
    for chord in ["alt-b", "alt-f", "alt-shift-b", "ctrl-w", "f2"] {
        assert!(!allowed_in_terminal(&ks(chord)), "{chord}");
    }
    let b = key_bindings();
    let f2 = b.iter().find(|x| is_chord(x, "f2")).unwrap();
    assert_eq!(
        f2.predicate().unwrap().to_string(),
        format!("{WORKSPACE} && !{TERMINAL} && !{INPUT}")
    );
}

#[test]
fn split_down_does_not_shadow_explain_analyze() {
    let b = key_bindings();
    let explain = b
        .iter()
        .filter(|x| is_chord(x, "ctrl-shift-e"))
        .collect::<Vec<_>>();
    assert!(
        explain
            .iter()
            .all(|x| x.predicate().unwrap().to_string() == QUERY_VIEW)
    );
    assert!(b.iter().any(|x| is_chord(x, os("cmd-shift-j", "ctrl-shift-j"))
        && x.predicate().unwrap().to_string().starts_with("Workspace")));
}

#[test]
fn new_ids_are_rebindable_and_conflict_checked() {
    let none = std::collections::BTreeMap::new();
    let chord = os("cmd-shift-w", "ctrl-shift-w");
    let hit = find_shortcut_conflict("zoom_pane", chord, &none).expect("conflict");
    assert_eq!(hit.id, "close_tab");
    for e in shortcut_reference_entries()
        .iter()
        .filter(|e| e.id == "select_tab_1" || e.id == "next_tab")
    {
        assert!(e.rebindable());
    }
}
