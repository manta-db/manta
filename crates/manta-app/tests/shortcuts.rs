use std::any::Any as _;

use gpui_kit::{KeyBinding, Keystroke};
use manta_app::ui::shortcuts::{
    COMPARE_SYNC, COMPARE_SYNC_SHORTCUT_LABEL, CopyGridCell, DeleteGridRows, ENGINE_PICKER,
    ER_DIAGRAM, ER_DIAGRAM_SHORTCUT_LABEL, OpenCompareSync, OpenErDiagram, RefreshErDiagram,
    TABLE_GRID, TERMINAL, WORKSPACE, allowed_in_terminal, key_bindings,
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
    assert_eq!(copy_bindings.len(), 1, "expected 1 CopyGridCell binding");
    assert!(is_chord(copy_bindings[0], copy_chord));
    assert_eq!(
        copy_bindings[0].predicate().unwrap().to_string(),
        TABLE_GRID
    );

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
